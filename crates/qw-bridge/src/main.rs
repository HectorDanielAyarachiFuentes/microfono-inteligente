mod config;

#[cfg(target_os = "linux")]
mod bridge;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cfg_path = args
        .first()
        .map(std::path::PathBuf::from)
        .unwrap_or_else(config::default_bridge_config_path);

    let cfg = match config::load_bridge_config(&cfg_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };

    #[cfg(target_os = "linux")]
    {
        if let Err(e) = bridge::run_bridge(cfg) {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = cfg;
        eprintln!("qw-bridge is Linux-only (Hyprland + XWayland); use quick-write-windows on Windows.");
        std::process::exit(1);
    }
}
