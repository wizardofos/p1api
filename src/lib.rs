//! p1api: read DSMR 5.0.2 telegrams from a P1 port, store them in Postgres
//! and serve them over a REST API.

pub mod api;
pub mod config;
pub mod crc;
pub mod daemon;
pub mod db;
pub mod framer;
pub mod service;
pub mod source;
pub mod state;
pub mod telegram;
