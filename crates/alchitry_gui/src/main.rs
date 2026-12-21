mod analysis;
mod document;
mod jobs;
mod language;
mod project;
mod settings;
mod toolchain_manager;
pub mod ui;
mod workspace;

fn main() {
    workspace::warm_component_catalog();
    workspace::run();
}

#[cfg(test)]
mod ui_tests;
