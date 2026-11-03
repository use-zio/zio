pub mod lexer;
#[allow(clippy::module_inception)] // reader::reader names the reader pass itself
pub mod reader;

pub use reader::{read, read_with_source};
