//! Strict 64-byte POD [`LunariaUiStyle`] and `taffy` layout computation bridge.
//!
//! See `SPECIFICATION.md` §6.3.

use bytemuck::{Pod, Zeroable};
use std::fmt;
use taffy::{
    AlignItems as TA, AvailableSpace, Dimension, Display as TD, FlexDirection as TFD,
    FlexWrap as TFW, JustifyContent as TJ, LengthPercentage, LengthPercentageAuto, NodeId,
    Position as TP, Rect, Size, Style, TaffyTree,
};

macro_rules! u8_enums {
    ($( $(#[$meta:meta])* $name:ident { $($var:ident = $val:expr),+ $(,)? } )*) => {$(
        $(#[$meta])*
        #[repr(u8)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name { $($var = $val),+ }
    )*};
}

u8_enums! {
    /// Display mode discriminant stored in [`LunariaUiStyle::display`].
    DisplayMode { Flex = 0, Block = 1, Grid = 2, None = 3 }
    /// Position mode discriminant stored in [`LunariaUiStyle::position`].
    PositionMode { Relative = 0, Absolute = 1 }
    /// Flex direction discriminant stored in [`LunariaUiStyle::flex_dir`].
    FlexDirection { Row = 0, Column = 1, RowReverse = 2, ColumnReverse = 3 }
    /// Cross-axis alignment discriminant stored in [`LunariaUiStyle::align_items`].
    AlignItems { Auto = 0, Start = 1, End = 2, Center = 3, Stretch = 4, Baseline = 5 }
    /// Main-axis justification discriminant stored in [`LunariaUiStyle::justify_content`].
    JustifyContent { Auto = 0, Start = 1, End = 2, Center = 3, SpaceBetween = 4, SpaceAround = 5, SpaceEvenly = 6 }
    /// Flex wrap discriminant stored in [`LunariaUiStyle::flex_wrap`].
    FlexWrap { NoWrap = 0, Wrap = 1, WrapReverse = 2 }
}

/// Flat 64-byte, 100% POD UI style struct shared across Lunaria scripts, Rust, and Go hosts.
///
/// Negative or `NaN` values in `size` or `min_size` are interpreted as `auto`.
/// `padding` and `margin` are ordered `[left, right, top, bottom]`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct LunariaUiStyle {
    pub display: u8,
    pub position: u8,
    pub flex_dir: u8,
    pub align_items: u8,
    pub justify_content: u8,
    pub flex_wrap: u8,
    pub _pad0: [u8; 2],
    pub size: [f32; 2],
    pub min_size: [f32; 2],
    pub padding: [f32; 4],
    pub margin: [f32; 4],
    pub gap: [f32; 2],
}

const _: () = assert!(core::mem::size_of::<LunariaUiStyle>() == 64);
const _: () = assert!(core::mem::align_of::<LunariaUiStyle>() == 4);

impl Default for LunariaUiStyle {
    fn default() -> Self {
        Self {
            size: [f32::NAN; 2],
            min_size: [f32::NAN; 2],
            ..Zeroable::zeroed()
        }
    }
}

const DISPLAYS: [TD; 4] = [TD::Flex, TD::Block, TD::Grid, TD::None];
const POSITIONS: [TP; 2] = [TP::Relative, TP::Absolute];
const FLEX_DIRS: [TFD; 4] = [TFD::Row, TFD::Column, TFD::RowReverse, TFD::ColumnReverse];
const ALIGNS: [Option<TA>; 6] =
    [None, Some(TA::Start), Some(TA::End), Some(TA::Center), Some(TA::Stretch), Some(TA::Baseline)];
const JUSTIFIES: [Option<TJ>; 7] = [
    None,
    Some(TJ::Start),
    Some(TJ::End),
    Some(TJ::Center),
    Some(TJ::SpaceBetween),
    Some(TJ::SpaceAround),
    Some(TJ::SpaceEvenly),
];
const WRAPS: [TFW; 3] = [TFW::NoWrap, TFW::Wrap, TFW::WrapReverse];

impl LunariaUiStyle {
    /// Converts this flat 64-byte POD style into a `taffy::Style`.
    pub fn to_taffy_style(&self) -> Style {
        let dim = |v: f32| finite_nonneg(v).map_or(Dimension::Auto, Dimension::Length);
        let pct = |v: f32| LengthPercentage::Length(v.max(0.0));
        let auto_len = |v: f32| {
            v.is_finite()
                .then_some(v)
                .map_or(LengthPercentageAuto::Auto, LengthPercentageAuto::Length)
        };
        Style {
            display: map_enum(self.display, &DISPLAYS, TD::Flex),
            position: map_enum(self.position, &POSITIONS, TP::Relative),
            flex_direction: map_enum(self.flex_dir, &FLEX_DIRS, TFD::Row),
            align_items: map_enum(self.align_items, &ALIGNS, None),
            justify_content: map_enum(self.justify_content, &JUSTIFIES, None),
            flex_wrap: map_enum(self.flex_wrap, &WRAPS, TFW::NoWrap),
            size: to_size(self.size, dim),
            min_size: to_size(self.min_size, dim),
            padding: to_rect(self.padding, pct),
            margin: to_rect(self.margin, auto_len),
            gap: to_size(self.gap, pct),
            ..Style::DEFAULT
        }
    }
}

fn finite_nonneg(v: f32) -> Option<f32> {
    (v.is_finite() && v >= 0.0).then_some(v)
}

fn map_enum<T: Copy>(idx: u8, table: &[T], default: T) -> T {
    table.get(idx as usize).copied().unwrap_or(default)
}

fn to_size<T>(v: [f32; 2], f: fn(f32) -> T) -> Size<T> {
    Size {
        width: f(v[0]),
        height: f(v[1]),
    }
}

fn to_rect<T>(v: [f32; 4], f: fn(f32) -> T) -> Rect<T> {
    Rect {
        left: f(v[0]),
        right: f(v[1]),
        top: f(v[2]),
        bottom: f(v[3]),
    }
}

/// Computed layout rectangle returned by [`compute_ui_layout`].
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct LunariaLayoutRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

const _: () = assert!(core::mem::size_of::<LunariaLayoutRect>() == 16);
const _: () = assert!(core::mem::align_of::<LunariaLayoutRect>() == 4);

/// Errors returned by [`compute_ui_layout`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayoutError {
    LengthMismatch {
        styles: usize,
        parents: usize,
    },
    InvalidParent {
        node: usize,
        parent: i32,
    },
    MultipleRoots,
    NoRoot,
    Taffy(String),
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LengthMismatch {
                styles,
                parents,
            } => {
                write!(f, "styles length ({styles}) does not match parents length ({parents})")
            }
            Self::InvalidParent {
                node,
                parent,
            } => {
                write!(f, "node {node} has invalid parent index {parent}")
            }
            Self::MultipleRoots => {
                write!(f, "layout tree must have exactly one root (parent == -1)")
            }
            Self::NoRoot => write!(f, "layout tree has no root node (parent == -1)"),
            Self::Taffy(msg) => write!(f, "taffy layout error: {msg}"),
        }
    }
}

impl std::error::Error for LayoutError {}

fn taffy_err<E: fmt::Display>(e: E) -> LayoutError {
    LayoutError::Taffy(e.to_string())
}

/// Computes flexbox/grid layout for a flat node tree described by `styles` and `parents`.
///
/// `parents[i] == -1` designates the single root node; all other entries must satisfy
/// `0 <= parents[i] < styles.len()` and `parents[i] != i`.
pub fn compute_ui_layout(
    styles: &[LunariaUiStyle],
    parents: &[i32],
    viewport_width: f32,
    viewport_height: f32,
) -> Result<Vec<LunariaLayoutRect>, LayoutError> {
    if styles.len() != parents.len() {
        return Err(LayoutError::LengthMismatch {
            styles: styles.len(),
            parents: parents.len(),
        });
    }
    if styles.is_empty() {
        return Ok(Vec::new());
    }

    let mut tree: TaffyTree<()> = TaffyTree::with_capacity(styles.len());
    let nodes: Vec<NodeId> = styles
        .iter()
        .map(|s| tree.new_leaf(s.to_taffy_style()).map_err(taffy_err))
        .collect::<Result<_, _>>()?;

    let mut root_idx: Option<usize> = None;
    for (idx, &parent) in parents.iter().enumerate() {
        match parent {
            -1 if root_idx.is_some() => return Err(LayoutError::MultipleRoots),
            -1 => root_idx = Some(idx),
            p if p < 0 || p as usize >= styles.len() || p as usize == idx => {
                return Err(LayoutError::InvalidParent {
                    node: idx,
                    parent,
                });
            }
            p => tree.add_child(nodes[p as usize], nodes[idx]).map_err(taffy_err)?,
        }
    }

    let root = root_idx.ok_or(LayoutError::NoRoot)?;
    let avail =
        |v: f32| finite_nonneg(v).map_or(AvailableSpace::MaxContent, AvailableSpace::Definite);
    tree.compute_layout(nodes[root], to_size([viewport_width, viewport_height], avail))
        .map_err(taffy_err)?;

    nodes
        .iter()
        .map(|&id| {
            tree.layout(id).map_err(taffy_err).map(|l| LunariaLayoutRect {
                x: l.location.x,
                y: l.location.y,
                width: l.size.width,
                height: l.size.height,
            })
        })
        .collect()
}
