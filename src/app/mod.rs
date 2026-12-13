//! Application internals used by the CLI.
//!
//! Rough guide:
//!
//! - `setup`, `state`, `models`: load and organize project data
//! - `localization`: language and translation handling
//! - `styles`, `scripts`, `images`, `compression`: asset pipeline
//! - `render`: turns state into final HTML pages

#[cfg(feature = "serve")]
pub mod cache;
#[cfg(any(feature = "serve", feature = "smtp"))]
pub mod email;
#[cfg(feature = "serve")]
pub mod environment;
#[cfg(any(feature = "serve", feature = "smtp"))]
pub mod limits;
#[cfg(feature = "serve")]
pub mod localization;
#[cfg(any(feature = "serve", feature = "smtp"))]
#[cfg_attr(not(feature = "serve"), allow(dead_code))]
pub mod models;
#[cfg(feature = "serve")]
pub mod rate_limit;
#[cfg(feature = "serve")]
pub mod setup;
#[cfg(feature = "serve")]
pub mod state;

#[cfg(feature = "serve")]
pub mod compression;
#[cfg(feature = "serve")]
pub mod images;
#[cfg(feature = "serve")]
pub mod pdf;
#[cfg(feature = "serve")]
pub mod render;
#[cfg(feature = "serve")]
pub mod scripts;
#[cfg(feature = "serve")]
pub mod styles;
