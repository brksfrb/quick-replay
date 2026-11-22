// QuickReplay: instant replays and screen recording from the system tray.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(any(windows, test))]
mod audio_device_policy;
#[cfg(any(windows, test))]
mod capture_policy;
#[cfg(any(windows, test))]
mod check_now;
mod config;
#[cfg(any(windows, test))]
mod conversion_policy;
#[cfg(all(windows, debug_assertions))]
mod devpng;
mod hotkey;
mod icon;
mod logger;
mod organize;
mod paths;
mod persist;
mod safety;

#[cfg(windows)]
mod capture;
#[cfg(windows)]
mod gui;
#[cfg(windows)]
mod install;
#[cfg(windows)]
mod ipc;
#[cfg(windows)]
mod service;
#[cfg(windows)]
mod supervisor;
#[cfg(windows)]
mod update;
#[cfg(any(windows, test))]
mod update_files;
#[cfg(any(windows, test))]
mod update_policy;
#[cfg(windows)]
mod win;
#[cfg(any(windows, test))]
mod window_lifecycle;

#[cfg(windows)]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |flag: &str| args.iter().any(|a| a == flag);

    if let Some(i) = args.iter().position(|arg| arg == "--selftest-restarts") {
        use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
        let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
        let path = paths::data_dir().join("selftest-restarts.log");
        logger::init(&path, "selftest-restarts");
        match capture::selftest::run_restarts(&args[i + 1..]) {
            Ok(summary) => {
                log::info!("PASS: {summary}");
                println!("PASS: {summary}");
            }
            Err(err) => {
                log::error!("FAIL: {err}");
                eprintln!("FAIL: {err}");
                std::process::exit(1);
            }
        }
        return;
    }

    if let Some(i) = args.iter().position(|arg| arg == "--selftest-encode") {
        match capture::selftest::run(&args[i + 1..]) {
            Ok(result) => println!("{result}"),
            Err(err) => {
                eprintln!("selftest-encode: {err}");
                std::process::exit(1);
            }
        }
        return;
    }

    if let Some(i) = args.iter().position(|arg| arg == "--apply-update") {
        update::run_helper(&args[i + 1..]);
        return;
    }

    if has("--gui") {
        logger::init(&paths::log_path(), "gui");
        let owner = args
            .iter()
            .position(|arg| arg == "--service-pid")
            .and_then(|i| args.get(i + 1))
            .and_then(|pid| pid.parse().ok());
        gui::run(owner);
        return;
    }
    logger::init(&paths::log_path(), "service");
    if has("--uninstall") {
        install::uninstall();
        return;
    }
    if let Some(command) = remote_command(&args) {
        // For scripts and macro keys (e.g. SteelSeries GG, Stream Deck): talk to the running app.
        if !ipc::send_to_service(command) {
            log::warn!("{command:?} ignored: QuickReplay isn't running");
        }
        return;
    }
    if !update::wait_for_handover(has("--updated") && !supervisor::is_child(&args)) {
        return;
    }
    let autostart = has("--autostart");
    if !autostart && install::install_if_needed() {
        // The installed copy has been started; this one is done.
        return;
    }
    if !supervisor::is_child(&args) && supervisor::enabled() {
        supervisor::run(&args);
        return;
    }
    service::run(service::StartMode {
        open_window: !autostart,
        first_run: has("--installed"),
        updated: has("--updated"),
        update_failed: has("--update-failed"),
        open_settings: has("--open-settings"),
    });
}

/// `--save-replay [seconds]`, `--toggle-recording`, `--toggle-buffer`, `--check-updates`, `--quit`.
#[cfg(windows)]
fn remote_command(args: &[String]) -> Option<ipc::Command> {
    let position = |flag: &str| args.iter().position(|a| a == flag);
    if let Some(i) = position("--save-replay") {
        let seconds = args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(0);
        return Some(ipc::Command::SaveReplay(seconds));
    }
    [
        ("--toggle-recording", ipc::Command::ToggleRecording),
        ("--toggle-buffer", ipc::Command::ToggleBuffer),
        ("--check-updates", ipc::Command::CheckUpdates),
        ("--quit", ipc::Command::Quit),
    ]
    .into_iter()
    .find(|(flag, _)| position(flag).is_some())
    .map(|(_, command)| command)
}

#[cfg(not(windows))]
fn main() {
    eprintln!("QuickReplay currently supports Windows only. Linux and macOS support is planned.");
    std::process::exit(1);
}
