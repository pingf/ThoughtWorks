use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use thoughtworks_plugin::host;
use thoughtworks_plugin::views::{Body, View, ViewEvent, Viewport, Views};
use thoughtworks_plugin::{Error, Invocation, Plugin, register_plugin};
use tw_license::{DEFAULT_PRODUCT, LicenseError, LicensePayload as License, VerifyOptions, verify_license};

const VIEW: &str = "browser";
const PUBLIC_KEY: &str = include_str!("../../license.pub");

#[derive(Default)]
struct BrowserPro;

fn license_path() -> Result<String, Error> {
    Ok(format!("{}/license.twlic", host::fs::plugin_dir()?))
}

fn now() -> Result<DateTime<Utc>, &'static str> {
    let time = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_| "Invalid system clock")?;
    DateTime::<Utc>::from_timestamp(time.as_secs() as i64, time.subsec_nanos()).ok_or("Invalid system clock")
}

fn verify(token: &str, public: &str, now: DateTime<Utc>) -> Result<License, &'static str> {
    verify_license(token, public, now, VerifyOptions::without_device(Some(DEFAULT_PRODUCT))).map_err(|err| match err {
        LicenseError::TooLarge => "The license file is too large",
        LicenseError::Unconfigured => "The license public key is unconfigured",
        LicenseError::Missing | LicenseError::Empty | LicenseError::Format => "Invalid license format",
        LicenseError::Signature => "Invalid license signature",
        LicenseError::Content | LicenseError::WrongProduct { .. } => "Invalid Browser Pro license",
        LicenseError::Period => "Invalid license validity period",
        LicenseError::Expired { .. } => "The license has expired",
        LicenseError::DeviceMismatch => "The license belongs to another device",
    })
}

fn verify_device(token: &str) -> Result<(), &'static str> {
    let args = json!({ "license": token }).to_string();
    let response = host::sidecar_call("agent", "license/check", &args)
        .map_err(|_| "The browser agent could not verify the device")?;
    if serde_json::from_str::<Value>(&response).ok().is_some_and(|value| value["valid"] == true) {
        Ok(())
    } else {
        Err("The license belongs to another device")
    }
}

fn checked_license(token: &str) -> Result<License, &'static str> {
    let license = verify(token, PUBLIC_KEY, now()?)?;
    if license.device.is_some() {
        verify_device(token)?;
    }
    Ok(license)
}

fn status() -> Result<License, &'static str> {
    let path = license_path().map_err(|_| "Could not open Browser Pro storage")?;
    let stored = match host::fs::read_file(&path) {
        Ok(stored) => stored,
        Err(Error::NotFound(_)) => return Err("LICENSE_REQUIRED"),
        Err(_) => return Err("Could not read the saved license"),
    };
    checked_license(stored.trim())
}

fn activate(token: &str) -> Result<License, &'static str> {
    let token = token.trim();
    let license = checked_license(token)?;
    let path = license_path().map_err(|_| "Could not open Browser Pro storage")?;
    host::fs::write_bytes(&path, token.as_bytes()).map_err(|_| "Could not save the license in Browser Pro storage")?;
    Ok(license)
}

fn control(mut message: Value) -> Result<(), Error> {
    if message["type"] == "ready" {
        message["browser"] = json!(host::setting_string("browserPro.browser").unwrap_or_else(|| "bundled".into()));
    }
    let result = match status() {
        Ok(_) => host::sidecar_call("agent", "view/message", &json!({ "data": message }).to_string())
            .map(drop)
            .map_err(|error| error.to_string()),
        Err(error) => Err(error.to_owned()),
    };
    if let Some(id) = message["requestId"].as_str().filter(|id| id.len() <= 64) {
        host::post_view_message(
            VIEW,
            &json!({ "type": "controlResult", "requestId": id, "error": result.err() }).to_string(),
        )?;
    }
    Ok(())
}

impl Plugin for BrowserPro {
    fn run_command(&mut self, id: &str, _ctx: &Invocation, _arg: Option<&str>) -> Result<Option<String>, Error> {
        Err(Error::NotFound(id.into()))
    }
}

impl Views for BrowserPro {
    fn render(&mut self, _view: &str, _viewport: Option<Viewport>, _ctx: &Invocation) -> Result<View, Error> {
        Ok(View { toolbar: vec![], body: Body::Message("Open the Browser Pro web panel.".into()), status: None })
    }

    fn handle(&mut self, view: &str, event: ViewEvent, _ctx: &Invocation) -> Result<(), Error> {
        if view != VIEW {
            return Ok(());
        }
        let ViewEvent::Message(text) = event else { return Ok(()) };
        let Ok(message) = serde_json::from_str::<Value>(&text) else { return Ok(()) };
        let result = match message["type"].as_str() {
            Some("licenseStatus") => status(),
            Some("activateLicense") => message["license"].as_str().ok_or("Enter your license").and_then(activate),
            Some(
                "ready"
                | "navigate"
                | "forceUnlock"
                | "clearProfile"
                | "input"
                | "recordStart"
                | "recordStop"
                | "recordClear"
                | "recordSave"
                | "recordList"
                | "recordExport"
                | "recordImport"
                | "recordDelete"
                | "recordReplay"
                | "recordStopReplay",
            ) => return control(message),
            _ => return Ok(()),
        };
        let mut response = match result {
            Ok(license) => {
                json!({ "type": "license", "valid": true, "licensee": license.licensee, "expiresAt": license.expires_at })
            }
            Err(error) => json!({ "type": "license", "valid": false, "error": error }),
        };
        response["viewId"] = message["viewId"].clone();
        host::post_view_message(VIEW, &response.to_string())
    }
}

register_plugin!(BrowserPro, views);

#[cfg(test)]
mod tests {
    use super::*;

    // Public fixture emitted by scripts/license.ts with a throwaway Ed25519 key.
    const KEY: &str = "WNd9W7sHVe5-qRX07g4pC-Hrq3CB_3EoeTB47K3ezVI";
    const TOKEN: &str = "eyJ2IjoxLCJwcm9kdWN0IjoidGhvdWdodHdvcmtzLmJyb3dzZXItcHJvIiwibGljZW5zZWUiOiJOb2RlIGZpeHR1cmUiLCJpc3N1ZWRBdCI6IjIwMjYtMTEtMzBUMTM6MDA6MDAuMDAwWiIsImV4cGlyZXNBdCI6IjIwMjYtMTItMzBUMTM6MDA6MDAuMDAwWiIsImRldmljZSI6ImFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWEifQ.ba-SsPIcv-bsEfjoMw6hJ97eWyUR3mhRjegPmqbOYuvDnuzahW_SHfDXI0m0C-E6l1HUVN1RjIFVfz01yTMRAQ";

    fn at(date: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(date).unwrap().to_utc()
    }

    #[test]
    fn accepts_the_node_license_format_and_preserves_device_claim() {
        let license = verify(TOKEN, KEY, at("2026-12-01T00:00:00Z")).unwrap();
        assert_eq!(license.licensee, "Node fixture");
        assert_eq!(license.device.as_deref(), Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"));
    }

    #[test]
    fn rejects_expired_tampered_and_unconfigured_licenses() {
        assert_eq!(verify(TOKEN, KEY, at("2026-12-30T13:00:00Z")).unwrap_err(), "The license has expired");
        let (payload, signature) = TOKEN.split_once('.').unwrap();
        let first = if signature.starts_with('B') { 'C' } else { 'B' };
        let token = format!("{payload}.{first}{}", &signature[1..]);
        assert!(verify(&token, KEY, at("2026-12-01T00:00:00Z")).is_err());
        assert!(verify(TOKEN, "UNCONFIGURED", at("2026-12-01T00:00:00Z")).is_err());
    }
}
