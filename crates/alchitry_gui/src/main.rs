#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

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
