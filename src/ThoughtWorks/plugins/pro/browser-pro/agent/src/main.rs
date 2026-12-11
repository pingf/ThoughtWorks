//! `tw-browser-agent`: Browser Pro sidecar. See `plans/5-browser-pro.md` §1.2, §1.3, §2.
mod browser;
mod cdp;
mod chrome;
mod device;
mod keys;
mod license;
mod lock;
mod media;
mod recorder;
mod rpc;
mod server;
mod snapshot;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

const USAGE: &str = "\
tw-browser-agent — Browser Pro sidecar (JSON-RPC over stdio)

USAGE:
    tw-browser-agent                     Serve the host protocol on stdin/stdout
    tw-browser-agent --device-fingerprint
                                         Print this machine's license device fingerprint
    tw-browser-agent --check-license <file>
                                         Verify a license file against the embedded key
    tw-browser-agent --version | --help

ENVIRONMENT:
    TW_PLUGIN_DATA_DIR   Plugin data directory (license.twlic, chrome/, profiles/)
    TW_WINDOW            IDE window label (one browser profile per window)
    TW_SIDECAR_TOKEN     64-char hex token for the media channel
    TW_BROWSER_PRO_CHROME_SHA256
                         Optional pinned SHA-256 of the Chrome for Testing zip";

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] => {}
        ["--version" | "-V"] => {
            println!("tw-browser-agent {}", env!("CARGO_PKG_VERSION"));
            return std::process::ExitCode::SUCCESS;
        }
        ["--help" | "-h"] => {
            println!("{USAGE}");
            return std::process::ExitCode::SUCCESS;
        }
        ["--device-fingerprint"] => {
            return match device::fingerprint() {
                Some(fingerprint) => {
                    println!("{fingerprint}");
                    std::process::ExitCode::SUCCESS
                }
                None => {
                    eprintln!("no stable machine id is available on this system");
                    std::process::ExitCode::FAILURE
                }
            };
        }
        ["--check-license", path] => {
            let token = match std::fs::read_to_string(path) {
                Ok(token) => token,
                Err(error) => {
                    eprintln!("{path}: {error}");
                    return std::process::ExitCode::FAILURE;
                }
            };
            return match license::verify(&token, license::PUBLIC_KEY, chrono::Utc::now(), device::fingerprint()) {
                Ok(license) => {
                    println!("valid: {} until {}", license.licensee, license.expires_at);
                    std::process::ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("invalid: {error}");
                    std::process::ExitCode::FAILURE
                }
            };
        }
        _ => {
            eprintln!("{USAGE}");
            return std::process::ExitCode::from(2);
        }
    }

    let runtime =
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("tokio runtime");
    runtime.block_on(serve());
    // Don't wait for detached tasks (downloads, readers) once the host has gone.
    runtime.shutdown_timeout(std::time::Duration::from_secs(1));
    std::process::ExitCode::SUCCESS
}

async fn serve() {
    let (rpc, mut outgoing) = rpc::Rpc::new();
    let app = server::App::new(rpc, server::Config::from_env());

    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(line) = outgoing.recv().await {
            if stdout.write_all(line.as_bytes()).await.is_err() || stdout.flush().await.is_err() {
                break;
            }
        }
    });

    let mut reader = BufReader::new(tokio::io::stdin());
    let mut line = Vec::new();
    loop {
        line.clear();
        match (&mut reader).take(rpc::MAX_LINE as u64 + 1).read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => break,
            Ok(_) if line.len() > rpc::MAX_LINE => {
                eprintln!("protocol: line exceeds 2 MiB; closing");
                break;
            }
            Ok(_) => {
                let trimmed = line.trim_ascii();
                if !trimmed.is_empty() {
                    app.handle_line(trimmed);
                }
            }
        }
    }
    // stdin closed: the host is gone or asked us to exit.
    let _ = app.handle("shutdown", serde_json::Value::Null).await;
    writer.abort();
}
