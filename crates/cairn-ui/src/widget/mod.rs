//! The widget kit: presentation primitives with no knowledge of Kubernetes.

pub mod code;
pub mod controls;
pub mod table;
pub mod tabs;
pub mod text_box;

pub use code::{LogLevel, LogLine, code_body, log_view, yaml_view};
pub use controls::{begin_text_selection, badge, button, copy_button, divider, dot, empty, icon, icon_button, kv, kv_mono, section_title, selectable_text, vdivider};
pub use table::{Cell, Row, TableColumn, data_table};
pub use tabs::{TabItem, segmented, tab_strip};
pub use text_box::TextBox;
