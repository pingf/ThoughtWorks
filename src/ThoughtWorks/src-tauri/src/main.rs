// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(target_os = "macos")]
mod macos_webview;

#[cfg(all(target_os = "macos", not(debug_assertions)))]
fn deny_debugger_attach() {
    // PT_DENY_ATTACH (31) instructs XNU to refuse ptrace/debugger attachment in release builds.
    const PT_DENY_ATTACH: i32 = 31;
    unsafe extern "C" {
        fn ptrace(request: i32, pid: i32, addr: *mut std::ffi::c_void, data: i32) -> i32;
    }
    // SAFETY: PT_DENY_ATTACH ignores pid/addr/data and only sets P_LNOATTACH on the current process.
    unsafe {
        let _ = ptrace(PT_DENY_ATTACH, 0, std::ptr::null_mut(), 0);
    }
}

fn main() {
    // Started by `ssh` / `git` as their askpass program: answer and exit, no UI.
    if let Some(code) = ide_ssh::askpass::run_helper() {
        std::process::exit(code);
    }
    #[cfg(all(target_os = "macos", not(debug_assertions)))]
    deny_debugger_attach();
    // A portable install's `thoughtworks.properties` moves the data directories.
    ide_host::data_dirs::load_properties_file();
    #[cfg(target_os = "macos")]
    macos_webview::ensure_modern_webkit();
    thoughtworks_lib::run()
}
