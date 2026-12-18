//! xdiffy: semantic, text-first diff for .xlsx workbooks.
//!
//! Pipeline: `xlsx::read` -> `model::Workbook` -> `diff::diff` -> `diff::WorkbookDiff`
//! -> one of the `render` frontends (text, markdown, json).

pub mod a1;
pub mod align;
pub mod diff;
pub mod formula;
pub mod model;
pub mod render;
pub mod template;
pub mod xlsx;
