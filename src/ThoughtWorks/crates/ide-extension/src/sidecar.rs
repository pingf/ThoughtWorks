//! Native executables explicitly declared by a plugin.
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub const SIDECAR_TARGET: &str = env!("TW_PLUGIN_TARGET");
pub const MAX_SIDECAR_FILE: u64 = 64 << 20;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Sidecar {
    pub id: String,
    pub program: BTreeMap<String, PathBuf>,
    #[serde(default)]
    pub args: Vec<String>,
}

pub(crate) fn valid_id(id: &str) -> bool {
    (1..=32).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

pub(crate) fn file_limit(sidecars: &[Sidecar], path: &Path) -> u64 {
    if sidecars.iter().any(|s| s.program.values().any(|p| p == path)) {
        MAX_SIDECAR_FILE
    } else {
        crate::MAX_PACKAGE_FILE
    }
}

pub(crate) fn parse(value: Option<toml::Value>) -> Result<Vec<Sidecar>, String> {
    let Some(value) = value else { return Ok(Vec::new()) };
    let sidecars: Vec<Sidecar> = crate::decode("sidecars", value)?;
    let mut ids = BTreeSet::new();
    for sidecar in &sidecars {
        if !valid_id(&sidecar.id) || !ids.insert(&sidecar.id) {
            return Err(format!("sidecars: invalid or duplicate id {:?}", sidecar.id));
        }
        if sidecar.program.is_empty() {
            return Err(format!("sidecar {}: program needs at least one target", sidecar.id));
        }
        for (target, path) in &sidecar.program {
            if target.split('-').count() < 3
                || target.len() > 96
                || !target.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'_'))
            {
                return Err(format!("sidecar {}: invalid target {target:?}", sidecar.id));
            }
            crate::check_relative(path, "sidecar program")?;
            if !path.starts_with("bin")
                || path == Path::new("bin")
                || path.to_str().is_none_or(|s| s.contains(['\\', ':']))
            {
                return Err(format!("sidecar {}: program must name a file under bin/", sidecar.id));
            }
        }
        if sidecar.args.iter().any(|arg| arg.contains('\0')) {
            return Err(format!("sidecar {}: args must not contain NUL", sidecar.id));
        }
    }
    Ok(sidecars)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Capability, MAX_PACKAGE_FILE, Manifest, Risk};

    #[test]
    fn sidecar_requires_119_and_declares_a_high_risk_capability() {
        let base = "id='test.sidecar'\nname='Sidecar'\nversion='1.0.0'\nengines.thoughtworks='^1.19'\n";
        let sidecar = "[[contributes.sidecars]]\nid='agent'\nprogram.x86_64-unknown-linux-gnu='bin/agent'\n";
        let parse = |s: &str| Manifest::parse(s);
        let m = parse(&format!("{base}{sidecar}")).unwrap();
        let cap = Capability::Sidecar("agent".into());
        assert!(m.declares(&cap));
        assert_eq!(cap.risk(), Risk::High);
        assert_eq!(file_limit(&m.sidecars, Path::new("bin/agent")), MAX_SIDECAR_FILE);
        assert_eq!(file_limit(&m.sidecars, Path::new("bin/other")), MAX_PACKAGE_FILE);
        for bad in [
            format!("{}{sidecar}", base.replace("1.19", "1.18")),
            format!("{base}{sidecar}{sidecar}"),
            format!("{base}{}", sidecar.replace("bin/agent", "../agent")),
            format!("{base}{}", sidecar.replace("bin/agent", "web/agent")),
            format!("{base}{}", sidecar.replace("'agent'", "'BAD'")),
            format!("{base}[capabilities]\nrequired=['sidecar:agent']\n"),
        ] {
            assert!(parse(&bad).is_err(), "{bad}");
        }
    }
}
