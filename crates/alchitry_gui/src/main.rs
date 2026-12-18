mod analysis;
mod document;
mod jobs;
mod language;
mod project;
mod settings;
pub mod svg_image;
mod toolchain_manager;
mod workspace;

fn main() {
    workspace::warm_component_catalog();
    workspace::run();
}

#[cfg(test)]
mod ui_tests;
