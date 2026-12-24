use std::{env, process, time::Duration};

use alchitry_mcp::{HostedLimits, run_hosted_http};

fn main() {
    let host = env::var("HOST").unwrap_or_else(|_| "0.0.0.0".to_owned());
    let port = env::var("PORT").unwrap_or_else(|_| "8080".to_owned());
    let bind_addr = format!("{host}:{port}");

    let mut limits = HostedLimits::default();
    if let Some(val) = env_usize("ALCHITRY_MCP_MAX_BODY_BYTES") {
        limits.max_body_bytes = val.max(4096);
    }
    if let Some(val) = env_usize("ALCHITRY_MCP_MAX_FILES") {
        limits.max_files = val.max(1);
    }
    if let Some(val) = env_usize("ALCHITRY_MCP_MAX_CONCURRENCY") {
        limits.max_concurrent_requests = val.max(1);
    }
    if let Some(secs) = env_usize("ALCHITRY_MCP_TIMEOUT_SECS") {
        limits.io_timeout = Duration::from_secs(secs.max(1) as u64);
    }

    if let Err(error) = run_hosted_http(&bind_addr, limits) {
        eprintln!("alchitry-mcp-hosted error: {error}");
        process::exit(1);
    }
}

fn env_usize(key: &str) -> Option<usize> {
    env::var(key).ok()?.trim().parse::<usize>().ok()
}
