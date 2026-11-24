//! Strict 64-byte POD [`LunariaUiStyle`] and `taffy` layout computation bridge.
//!
//! See `SPECIFICATION.md` §6.3.

use bytemuck::{Pod, Zeroable};
use std::fmt;
use taffy::{
    AvailableSpace, Dimension, LengthPercentage, LengthPercentageAuto, NodeId, Rect, Size, Style,
    TaffyTree,
};

/// Display mode discriminant stored in [`LunariaUiStyle::display`].
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayMode {
    Flex = 0,
    Block = 1,
    Grid = 2,
    None = 3,
}

/// Position mode discriminant stored in [`LunariaUiStyle::position`].
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PositionMode {
    Relative = 0,
    Absolute = 1,
}

/// Flex direction discriminant stored in [`LunariaUiStyle::flex_dir`].
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlexDirection {
    Row = 0,
    Column = 1,
    RowReverse = 2,
    ColumnReverse = 3,
}

/// Cross-axis alignment discriminant stored in [`LunariaUiStyle::align_items`].
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlignItems {
    Auto = 0,
    Start = 1,
    End = 2,
    Center = 3,
    Stretch = 4,
    Baseline = 5,
}

/// Main-axis justification discriminant stored in [`LunariaUiStyle::justify_content`].
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JustifyContent {
    Auto = 0,
    Start = 1,
    End = 2,
    Center = 3,
    SpaceBetween = 4,
    SpaceAround = 5,
    SpaceEvenly = 6,
}

/// Flex wrap discriminant stored in [`LunariaUiStyle::flex_wrap`].
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlexWrap {
    NoWrap = 0,
    Wrap = 1,
    WrapReverse = 2,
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
            display: DisplayMode::Flex as u8,
            position: PositionMode::Relative as u8,
            flex_dir: FlexDirection::Row as u8,
            align_items: AlignItems::Auto as u8,
            justify_content: JustifyContent::Auto as u8,
            flex_wrap: FlexWrap::NoWrap as u8,
            _pad0: [0; 2],
            size: [f32::NAN, f32::NAN],
            min_size: [f32::NAN, f32::NAN],
            padding: [0.0; 4],
            margin: [0.0; 4],
            gap: [0.0; 2],
        }
    }
}

impl LunariaUiStyle {
    /// Converts this flat 64-byte POD style into a `taffy::Style`.
    pub fn to_taffy_style(&self) -> Style {
        Style {
            display: match self.display {
                1 => taffy::Display::Block,
                2 => taffy::Display::Grid,
                3 => taffy::Display::None,
                _ => taffy::Display::Flex,
            },
            position: match self.position {
                1 => taffy::Position::Absolute,
                _ => taffy::Position::Relative,
            },
            flex_direction: match self.flex_dir {
                1 => taffy::FlexDirection::Column,
                2 => taffy::FlexDirection::RowReverse,
                3 => taffy::FlexDirection::ColumnReverse,
                _ => taffy::FlexDirection::Row,
            },
            align_items: match self.align_items {
                1 => Some(taffy::AlignItems::Start),
                2 => Some(taffy::AlignItems::End),
                3 => Some(taffy::AlignItems::Center),
                4 => Some(taffy::AlignItems::Stretch),
                5 => Some(taffy::AlignItems::Baseline),
                _ => None,
            },
            justify_content: match self.justify_content {
                1 => Some(taffy::JustifyContent::Start),
                2 => Some(taffy::JustifyContent::End),
                3 => Some(taffy::JustifyContent::Center),
                4 => Some(taffy::JustifyContent::SpaceBetween),
                5 => Some(taffy::JustifyContent::SpaceAround),
                6 => Some(taffy::JustifyContent::SpaceEvenly),
                _ => None,
            },
            flex_wrap: match self.flex_wrap {
                1 => taffy::FlexWrap::Wrap,
                2 => taffy::FlexWrap::WrapReverse,
                _ => taffy::FlexWrap::NoWrap,
            },
            size: Size {
                width: to_dimension(self.size[0]),
                height: to_dimension(self.size[1]),
            },
            min_size: Size {
                width: to_dimension(self.min_size[0]),
                height: to_dimension(self.min_size[1]),
            },
            padding: Rect {
                left: LengthPercentage::Length(self.padding[0].max(0.0)),
                right: LengthPercentage::Length(self.padding[1].max(0.0)),
                top: LengthPercentage::Length(self.padding[2].max(0.0)),
                bottom: LengthPercentage::Length(self.padding[3].max(0.0)),
            },
            margin: Rect {
                left: to_length_auto(self.margin[0]),
                right: to_length_auto(self.margin[1]),
                top: to_length_auto(self.margin[2]),
                bottom: to_length_auto(self.margin[3]),
            },
            gap: Size {
                width: LengthPercentage::Length(self.gap[0].max(0.0)),
                height: LengthPercentage::Length(self.gap[1].max(0.0)),
            },
            ..Style::DEFAULT
        }
    }
}

fn to_dimension(v: f32) -> Dimension {
    if v.is_finite() && v >= 0.0 {
        Dimension::Length(v)
    } else {
        Dimension::Auto
    }
}

fn to_length_auto(v: f32) -> LengthPercentageAuto {
    if v.is_finite() {
        LengthPercentageAuto::Length(v)
    } else {
        LengthPercentageAuto::Auto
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
    let mut nodes: Vec<NodeId> = Vec::with_capacity(styles.len());
    for style in styles {
        let id =
            tree.new_leaf(style.to_taffy_style()).map_err(|e| LayoutError::Taffy(e.to_string()))?;
        nodes.push(id);
    }

    let mut root_idx: Option<usize> = None;
    for (idx, &parent) in parents.iter().enumerate() {
        if parent == -1 {
            if root_idx.is_some() {
                return Err(LayoutError::MultipleRoots);
            }
            root_idx = Some(idx);
        } else if parent < 0 || (parent as usize) >= styles.len() || (parent as usize) == idx {
            return Err(LayoutError::InvalidParent {
                node: idx,
                parent,
            });
        } else {
            tree.add_child(nodes[parent as usize], nodes[idx])
                .map_err(|e| LayoutError::Taffy(e.to_string()))?;
        }
    }

    let root = root_idx.ok_or(LayoutError::NoRoot)?;
    let available = Size {
        width: to_available_space(viewport_width),
        height: to_available_space(viewport_height),
    };
    tree.compute_layout(nodes[root], available).map_err(|e| LayoutError::Taffy(e.to_string()))?;

    let mut out = Vec::with_capacity(styles.len());
    for &id in &nodes {
        let layout = tree.layout(id).map_err(|e| LayoutError::Taffy(e.to_string()))?;
        out.push(LunariaLayoutRect {
            x: layout.location.x,
            y: layout.location.y,
            width: layout.size.width,
            height: layout.size.height,
        });
    }
    Ok(out)
}

fn to_available_space(v: f32) -> AvailableSpace {
    if v.is_finite() && v >= 0.0 {
        AvailableSpace::Definite(v)
    } else {
        AvailableSpace::MaxContent
    }
}
