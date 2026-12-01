#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

#[cfg(any(windows, test))]
mod model;
#[cfg(windows)]
mod platform;

#[cfg(windows)]
fn main() {
    platform::bridge::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("OpenGCC requires Windows 10 or 11 (x64).");
}
