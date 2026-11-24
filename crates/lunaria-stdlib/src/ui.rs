//! `std.ui` — declarative UI builders (`SlotNode`, `Row`, `Column`, `BentoGrid`,
//! `GravityCluster`, `match_lod`, `Portal`) bridged to `lunaria-ffi::LunariaUiStyle` and `taffy`.

use crate::math::Rect;
use lunaria_ffi::{
    AlignItems, DisplayMode, FlexDirection, FlexWrap, JustifyContent, LayoutError, LunariaUiStyle,
    PositionMode, compute_ui_layout,
};
use lunaria_handles::HandleKey;
use serde::{Deserialize, Serialize};

/// Semantic zoom level-of-detail (LOD) buckets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LodLevel {
    Anchor,
    Capsule,
    Cluster,
    Workbench,
}

/// Zoom thresholds separating [`LodLevel`] transitions.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct LodThresholds {
    pub capsule: f32,
    pub cluster: f32,
    pub workbench: f32,
}

impl Default for LodThresholds {
    fn default() -> Self {
        Self {
            capsule: 0.35,
            cluster: 0.75,
            workbench: 1.5,
        }
    }
}

/// Maps a continuous camera `zoom` factor to a semantic [`LodLevel`].
pub fn match_lod(zoom: f32, thresholds: LodThresholds) -> LodLevel {
    if zoom < thresholds.capsule {
        LodLevel::Anchor
    } else if zoom < thresholds.cluster {
        LodLevel::Capsule
    } else if zoom < thresholds.workbench {
        LodLevel::Cluster
    } else {
        LodLevel::Workbench
    }
}

/// Viewport edge for [`PortalMode::EdgeDrawer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DrawerEdge {
    Left,
    Right,
    Top,
    Bottom,
}

/// Overlay presentation mode for [`Portal`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PortalMode {
    CloudPopup,
    EdgeDrawer {
        edge: DrawerEdge,
    },
}

/// Semantic kind of a declarative [`SlotNode`].
#[derive(Clone, Debug, PartialEq)]
pub enum SlotKind {
    Row,
    Column,
    BentoGrid {
        columns: u32,
        snap: bool,
    },
    GravityCluster {
        attraction: f32,
        repulsion: f32,
    },
    Portal {
        mode: PortalMode,
    },
    Text(String),
    Image(HandleKey),
    Custom(String),
}

/// Declarative UI tree node backed by a 64-byte POD [`LunariaUiStyle`].
#[derive(Clone, Debug, PartialEq)]
pub struct SlotNode {
    pub kind: SlotKind,
    pub style: LunariaUiStyle,
    pub shader: Option<HandleKey>,
    pub children: Vec<SlotNode>,
}

macro_rules! style_setters {
    (pair: $($pfn:ident => $pfield:ident),* ; quad: $($qfn:ident => $qfield:ident),* ; enum: $($efn:ident => $efield:ident : $ety:ty),* $(,)?) => {
        $(pub fn $pfn(mut self, a: f32, b: f32) -> Self { self.style.$pfield = [a, b]; self })*
        $(pub fn $qfn(mut self, all: f32) -> Self { self.style.$qfield = [all; 4]; self })*
        $(pub fn $efn(mut self, val: $ety) -> Self { self.style.$efield = val as u8; self })*
    };
}

impl SlotNode {
    pub fn new(kind: SlotKind) -> Self {
        Self {
            kind,
            style: LunariaUiStyle::default(),
            shader: None,
            children: Vec::new(),
        }
    }

    fn flex(kind: SlotKind, init: impl FnOnce(&mut LunariaUiStyle)) -> Self {
        let mut node = Self::new(kind);
        node.style.display = DisplayMode::Flex as u8;
        init(&mut node.style);
        node
    }

    pub fn row() -> Self {
        Self::flex(SlotKind::Row, |s| s.flex_dir = FlexDirection::Row as u8)
    }
    pub fn column() -> Self {
        Self::flex(SlotKind::Column, |s| s.flex_dir = FlexDirection::Column as u8)
    }

    pub fn bento_grid(columns: u32, snap: bool) -> Self {
        Self::flex(
            SlotKind::BentoGrid {
                columns: columns.max(1),
                snap,
            },
            |s| {
                s.flex_dir = FlexDirection::Row as u8;
                s.flex_wrap = FlexWrap::Wrap as u8;
            },
        )
    }

    pub fn gravity_cluster(attraction: f32, repulsion: f32) -> Self {
        Self::flex(
            SlotKind::GravityCluster {
                attraction,
                repulsion,
            },
            |s| {
                s.position = PositionMode::Relative as u8;
            },
        )
    }

    pub fn portal(mode: PortalMode) -> Self {
        Self::flex(
            SlotKind::Portal {
                mode,
            },
            |s| s.position = PositionMode::Absolute as u8,
        )
    }

    pub fn text(content: impl Into<String>) -> Self {
        Self::new(SlotKind::Text(content.into()))
    }
    pub fn image(rid: HandleKey) -> Self {
        Self::new(SlotKind::Image(rid))
    }
    pub fn custom(name: impl Into<String>) -> Self {
        Self::new(SlotKind::Custom(name.into()))
    }

    style_setters! {
        pair: size => size, min_size => min_size, gap_xy => gap;
        quad: padding => padding, margin => margin;
        enum: align_items => align_items: AlignItems, justify_content => justify_content: JustifyContent, position => position: PositionMode
    }

    pub fn padding_xy(mut self, horizontal: f32, vertical: f32) -> Self {
        self.style.padding = [horizontal, horizontal, vertical, vertical];
        self
    }

    pub fn gap(self, gap: f32) -> Self {
        self.gap_xy(gap, gap)
    }
    pub fn shader(mut self, shader_rid: HandleKey) -> Self {
        self.shader = Some(shader_rid);
        self
    }
    pub fn child(mut self, child: SlotNode) -> Self {
        self.children.push(child);
        self
    }
    pub fn children(mut self, iter: impl IntoIterator<Item = SlotNode>) -> Self {
        self.children.extend(iter);
        self
    }

    /// Flattens this declarative tree and computes layout rectangles via `lunaria_ffi::compute_ui_layout`.
    pub fn compute_layout(
        &self,
        viewport_width: f32,
        viewport_height: f32,
    ) -> Result<UiLayoutTree, LayoutError> {
        let (mut styles, mut parents, mut kinds) = (Vec::new(), Vec::new(), Vec::new());
        flatten_node(self, -1, &mut styles, &mut parents, &mut kinds);
        let rects = compute_ui_layout(&styles, &parents, viewport_width, viewport_height)?;
        let nodes = kinds
            .into_iter()
            .zip(parents)
            .zip(rects)
            .map(|((kind, parent), rect)| LaidOutNode {
                kind,
                parent,
                rect: Rect::from(rect),
            })
            .collect();
        Ok(UiLayoutTree {
            nodes,
        })
    }
}

fn flatten_node(
    node: &SlotNode,
    parent: i32,
    styles: &mut Vec<LunariaUiStyle>,
    parents: &mut Vec<i32>,
    kinds: &mut Vec<SlotKind>,
) {
    let idx = styles.len() as i32;
    styles.push(node.style);
    parents.push(parent);
    kinds.push(node.kind.clone());
    for child in &node.children {
        flatten_node(child, idx, styles, parents, kinds);
    }
}

/// A single node in a laid-out [`UiLayoutTree`].
#[derive(Clone, Debug, PartialEq)]
pub struct LaidOutNode {
    pub kind: SlotKind,
    pub parent: i32,
    pub rect: Rect,
}

/// Flat layout result produced by [`SlotNode::compute_layout`].
#[derive(Clone, Debug, PartialEq)]
pub struct UiLayoutTree {
    pub nodes: Vec<LaidOutNode>,
}

impl UiLayoutTree {
    impl_accessors! {
        pub fn len(&self) -> usize { self.nodes.len() }
        pub fn is_empty(&self) -> bool { self.nodes.is_empty() }
        pub fn root(&self) -> Option<&LaidOutNode> { self.nodes.first() }
    }
}

macro_rules! ui_builder {
    ($($doc:literal, $name:ident => $method:ident ($($arg:ident : $ty:ty),*));* $(;)?) => {
        $(
            #[doc = $doc]
            pub struct $name;
            impl $name {
                pub fn build($($arg: $ty),*) -> SlotNode { SlotNode::$method($($arg),*) }
            }
        )*
    };
}

ui_builder! {
    "Convenience builder for horizontal flex rows.", Row => row();
    "Convenience builder for vertical flex columns.", Column => column();
    "Convenience builder for magnetic bento grids.", BentoGrid => bento_grid(columns: u32, snap: bool);
    "Convenience builder for unbounded gravity clusters.", GravityCluster => gravity_cluster(attraction: f32, repulsion: f32);
    "Convenience builder for Z-axis overlay portals.", Portal => portal(mode: PortalMode);
}
