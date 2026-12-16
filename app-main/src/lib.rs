//! KlipTunnel: Einstiegspunkt der Android-App und Verdrahtung aller Crates.
#![cfg_attr(not(target_os = "android"), allow(dead_code))]

mod engine;
mod netinfo;
mod platform;
mod scan;

#[cfg(target_os = "android")]
mod android;

#[cfg(test)]
mod tests;
