use gmail_notifier::config::{load_config, save_config};
use gmail_notifier::desktop::integration;
use gmail_notifier::ipc::{call_daemon_bool, DaemonCommand, DaemonStatus};
use gmail_notifier::monitor::{run_daemon, UiBridge};
use gmail_notifier::ui;
use std::sync::Arc;
use tokio::sync::{mpsc, RwLock};
use tracing_subscriber::EnvFilter;

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let args: Vec<String> = std::env::args().skip(1).collect();

    if args.iter().any(|a| a == "-h" || a == "--help") {
        print_help();
        return;
    }

    if args.iter().any(|a| a == "--settings-dialog") {
        if let Err(err) = ui::run_settings_dialog() {
            eprintln!("Failed to open Settings dialog: {err}");
            std::process::exit(1);
        }
        return;
    }

    if args.iter().any(|a| a == "--install-desktop") {
        let mut cfg = load_config().unwrap_or_default();
        cfg.auto_integrate_desktop = true;
        let _ = save_config(&cfg);
        match integration::install_desktop_integration() {
            Ok(info) => println!(
                "Desktop & Dock integration installed (exec: {}).",
                info.exec_path
            ),
            Err(err) => {
                eprintln!("Failed to install desktop integration: {err}");
                std::process::exit(1);
            }
        }
        return;
    }

    if args.iter().any(|a| a == "--uninstall-desktop") {
        let mut cfg = load_config().unwrap_or_default();
        cfg.auto_integrate_desktop = false;
        let _ = save_config(&cfg);
        match integration::uninstall_desktop_integration() {
            Ok(()) => println!("Desktop & Dock integration removed."),
            Err(err) => {
                eprintln!("Failed to remove desktop integration: {err}");
                std::process::exit(1);
            }
        }
        return;
    }

    let force_show_settings = args.iter().any(|a| a == "--settings");

    let check_rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("Failed to start Tokio runtime");

    if args.iter().any(|a| a == "--open-gmail") {
        if check_rt.block_on(call_daemon_bool("OpenGmail")).is_err() {
            if let Err(err) = open::that(gmail_notifier::gmail::GMAIL_WEB_URL) {
                eprintln!("Failed to open Gmail in browser: {err}");
                std::process::exit(1);
            }
        }
        return;
    }

    if args.iter().any(|a| a == "--check") {
        match check_rt.block_on(call_daemon_bool("CheckNow")) {
            Ok(_) => println!("Immediate check requested."),
            Err(_) => {
                eprintln!("No running Gmail Notifier service found.");
                std::process::exit(1);
            }
        }
        return;
    }

    if args.iter().any(|a| a == "--quit") {
        match check_rt.block_on(call_daemon_bool("Quit")) {
            Ok(_) => println!("Shutdown request sent."),
            Err(_) => {
                eprintln!("No running Gmail Notifier service found.");
                std::process::exit(1);
            }
        }
        return;
    }

    // If an instance is already running, focus its window (or open Gmail) and exit
    let already_running = check_rt.block_on(async {
        let cfg = load_config().unwrap_or_default();
        if !force_show_settings && cfg.open_gmail_on_dock_click {
            if call_daemon_bool("OpenGmail").await.is_ok() {
                return true;
            }
        } else if call_daemon_bool("ShowSettings").await.is_ok() {
            return true;
        }
        false
    });
    drop(check_rt);

    if already_running {
        return;
    }

    // Single-process Dock anchor (Chrome+Gmail browser preview minimized in the Dock)
    // + background Tokio daemon + on-demand Settings dialog.
    let status = Arc::new(RwLock::new(DaemonStatus::default()));
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<DaemonCommand>();
    let bridge = UiBridge::new(status, cmd_tx.clone());
    let daemon_bridge = bridge.clone();

    if force_show_settings {
        let _ = cmd_tx.send(DaemonCommand::ShowSettings);
    }

    let daemon_handle = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("Failed to start background Tokio runtime");
        if let Err(err) = rt.block_on(run_daemon(daemon_bridge, cmd_rx)) {
            tracing::error!("Fatal error in Gmail Notifier service: {err}");
        }
    });

    if let Err(err) = ui::run_app_window(bridge) {
        eprintln!("Failed to run application window: {err}");
    }

    let _ = cmd_tx.send(DaemonCommand::Quit);
    let _ = daemon_handle.join();
}

fn print_help() {
    println!(
        "Gmail Notifier for Linux\n\n\
         Usage:\n  \
           gmail-notifier                     Start app (minimized in Dock if already signed in)\n  \
           gmail-notifier --open-gmail        Open Gmail in the default browser\n  \
           gmail-notifier --settings          Start or focus the Settings window\n  \
           gmail-notifier --check             Trigger an immediate email check\n  \
           gmail-notifier --quit              Stop Gmail Notifier\n  \
           gmail-notifier --install-desktop   Install/update Dock .desktop entry and icon\n  \
           gmail-notifier --uninstall-desktop Remove Dock .desktop entry, icon, and autostart\n  \
           gmail-notifier --help              Show this help message"
    );
}
