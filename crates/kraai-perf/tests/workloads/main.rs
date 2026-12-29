// Clippy only applies its allow-*-in-tests settings to helpers under a `cfg(test)` ancestor.
#![cfg(test)]
#![cfg(unix)]

mod acp;
mod catalog;
mod chat;
mod context;
mod fixtures;
mod images;
mod nushell;
mod persistence;
mod refresh;
mod startup;
mod turns;
mod typing;
mod undo;
