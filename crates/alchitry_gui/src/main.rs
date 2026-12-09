mod analysis;
mod document;
mod jobs;
mod language;
mod project;
mod workspace;

fn main() {
    workspace::run();
}

#[cfg(test)]
mod ui_tests;
