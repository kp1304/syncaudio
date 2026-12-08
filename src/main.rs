mod align;
mod control;
mod diag;
mod dsp;
mod engine;
mod media;
mod firewall;
mod install;
mod net;
mod netif;
mod serve;
mod settings;
mod sink;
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

    let engine = engine::Engine::start(settings::Settings::load());
    let hosting = serve::Hosting::new(engine.clone(), port);
    let app = web::router(engine, hosting.clone());

    println!("SyncAudio is running on {}.", hosting.name);
    println!("  On this device:  http://localhost:{port}");
    println!("  Other devices: open the page above and see \"Networks\" for the links.");
    println!("Close this window to stop.");

    if open_browser {
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", &format!("http://localhost:{port}")])
            .spawn();
    }

    hosting.run(app).await?;
    Ok(())
}
