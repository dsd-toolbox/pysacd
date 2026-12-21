//! Shared metadata, naming and tag code (planned; see ../INVENTORY.md) and the output writers.

pub mod reader;
pub mod engine;
pub mod writers;
pub mod area;
pub mod run;
pub mod json;
pub mod musicbrainz;
pub mod tags;
pub mod pcm;
pub mod flac;
#[cfg(feature = "scarletbook")]
pub mod scarletbook;
