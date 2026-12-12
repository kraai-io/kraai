mod diagnostic;
mod full_output;
mod marker;
mod rows;
mod segments;
mod splice;
mod toon;
mod value;

use serde::{Deserialize, Serialize};

pub(crate) use diagnostic::{Diagnostic, Origin};
pub(crate) use full_output::Limits;
pub use full_output::recover_output_file;
pub(crate) use marker::Marker;
pub use splice::OutputFiles;
pub(crate) use splice::{RenderTargets, render};
pub(crate) use value::OutputValue;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) enum OutputFrame {
    Value { id: u64, value: OutputValue },
    Items { list: u64, values: Vec<OutputValue> },
    ListEnd { id: u64, list: u64 },
    Diagnostic { id: u64, diagnostic: Diagnostic },
}
