//! Host FFI interop & UI layout bridge for Lunaria.
//!
//! Provides:
//! - [`schema::StructLayoutSchema`] with explicit zeroed padding (`_padN`) for `bytemuck::Pod` safety.
//! - [`uniform::UniformPacking`] supporting `TightC`, `Metal`, and `Std140` GPU uniform packing.
//! - [`ui::LunariaUiStyle`] (strict 64-byte POD) and [`taffy`] layout computation bridge.
//! - [`c_abi`] `extern "C"` exports for Rust/Go hosts.

pub mod c_abi;
pub mod schema;
pub mod ui;
pub mod uniform;

pub use schema::{FieldLayout, FieldSpec, SchemaError, StructLayoutSchema};
pub use ui::{
    AlignItems, DisplayMode, FlexDirection, FlexWrap, JustifyContent, LayoutError,
    LunariaLayoutRect, LunariaUiStyle, PositionMode, compute_ui_layout,
};
pub use uniform::{PackingRule, UniformPacking, UniformSlot, place_uniform_slot};
