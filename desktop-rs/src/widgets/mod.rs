//! Widgets compartidos de la app.

pub mod body_view;
pub mod code_editor;
pub mod diff_view;
pub mod schema_form;
pub mod selection;
pub mod split;
pub mod status_badge;
mod web_render;

pub use body_view::{BodyView, Kind, split_message};
pub use code_editor::{CodeEditor, Highlight};
pub use diff_view::diff_view;
pub use schema_form::schema_form;
pub use split::{Axis, split};
pub use status_badge::{method_label, status_badge};
