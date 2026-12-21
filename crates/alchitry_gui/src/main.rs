mod language;
mod panels;
mod services;
mod theme;
pub mod ui;
mod windows;
mod workspace;

fn main() {
    windows::warm_component_catalog();
    workspace::run();
}

#[cfg(test)]
mod ui_tests;
