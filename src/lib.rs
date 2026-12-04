#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

mod client;
mod events;
mod imports;
pub mod models;
pub mod operations;
mod pagination;
pub mod resources;
pub mod webhooks;

pub use client::{ApiError, ClientBuilder, Error, Fiscalbase, Response, Result};
pub use reqwest::{StatusCode, header::HeaderMap};
