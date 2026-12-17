mod config;
mod http;
mod poller;
mod server;
mod session;

fn main() {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "config.conf".to_string());
    let (cfg, errors) = match config::load(std::path::Path::new(&path)) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("could not read configuration file '{path}': {e}");
            std::process::exit(1);
        }
    };

    for e in &errors {
        eprintln!("config error: {e}");
    }
    if cfg.servers.is_empty() {
        eprintln!("no valid server blocks in '{path}', nothing to run");
        std::process::exit(1);
    }
    if !errors.is_empty() {
        eprintln!(
            "{} server block(s) rejected, continuing with {} valid block(s)",
            errors.len(),
            cfg.servers.len()
        );
    }

    if let Err(e) = server::run(cfg) {
        eprintln!("server startup/runtime error: {e}");
        std::process::exit(1);
    }
}
