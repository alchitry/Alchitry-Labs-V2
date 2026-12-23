#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod language;
mod panels;
mod services;
mod theme;
pub mod ui;
mod windows;
mod workspace;

fn main() {
    let saved_settings = services::settings::SettingsStore::load_default();
    let telemetry_config =
        alchitry_analytics::TelemetryConfig::from_env("alchitry-labs", env!("CARGO_PKG_VERSION"))
            .with_analytics_enabled(saved_settings.settings().send_analytics.unwrap_or(false))
            .with_crash_reporting_enabled(
                saved_settings
                    .settings()
                    .send_crash_reports
                    .unwrap_or(false),
            );
    let _telemetry_guard = alchitry_analytics::init(telemetry_config);

    windows::warm_component_catalog();
    std::thread::Builder::new()
        .name("alchitry-primitive-sv-warm".to_owned())
        .spawn(alchitry_project::warm_primitive_sv_cache)
        .ok();
    workspace::run(saved_settings);
}

#[cfg(test)]
mod ui_tests;
