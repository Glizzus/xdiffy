//! xdiffy: semantic, text-first diff for .xlsx workbooks and .docx documents.
//!
//! Workbooks: `xlsx::read` -> `model::Workbook` -> `diff::diff` -> `diff::WorkbookDiff`
//! -> one of the `render` frontends (text, markdown, json).
//!
//! Documents: `docx::read` -> `doc_model::Document` -> `diff::doc::diff` -> `diff::doc::DocDiff`
//! -> one of the `render::doc` frontends. `ooxml::sniff` tells the two apart.

pub mod a1;
pub mod align;
pub mod diff;
pub mod doc_model;
pub mod docx;
pub mod formula;
pub mod model;
pub mod ooxml;
pub mod render;
pub mod textdiff;
pub mod xlsx;
