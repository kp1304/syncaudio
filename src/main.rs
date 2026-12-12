// No console window in release builds: SyncAudio lives in the tray.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod align;
mod micsync;
mod control;
mod diag;
mod dsp;
mod engine;
mod media;
mod firewall;
mod hotspot;
mod install;
mod net;
#[cfg(target_os = "linux")]
mod pulse;
mod netif;
mod serve;
mod settings;
mod sink;
mod tray;
mod web;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let port: u16 = args
        .iter()
        .position(|a| a == "--port")
        .and_then(|i| args.get(i + 1))
        .and_then(|p| p.parse().ok())
        .unwrap_or(8787);
    let open_browser = !args.iter().any(|a| a == "--no-browser");
    let quiet = args.iter().any(|a| a == "--quiet");
    if args.iter().any(|a| a == "--install") {
        return install::install(quiet);
    }
    if args.iter().any(|a| a == "--uninstall") {
        return install::uninstall(quiet);
    }

    // Clean up after an install that was deleted by hand.
    install::repair_leftovers();

    // Already running: just open its page instead of starting a second copy.
    if std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), std::time::Duration::from_millis(500)).is_ok() {
        tray::open_page(port);
        return Ok(());
    }

    let engine = engine::Engine::start(settings::Settings::load());
    let hosting = serve::Hosting::new(engine.clone(), port);
    let app = web::router(engine, hosting.clone());

    println!("SyncAudio is running on {}: http://localhost:{port}", hosting.name);
    tray::start(port);
    if open_browser {
        tray::open_page(port);
    }

    hosting.run(app).await?;
    Ok(())
}
