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
    /// Micro halo anchor (furthest zoom out).
    Anchor,
    /// Compact capsule card.
    Capsule,
    /// Interactive gravity cluster.
    Cluster,
    /// Full multi-column bento workbench (closest zoom in).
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
    /// In-place depth-of-field cloud popup.
    CloudPopup,
    /// Viewport-edge snapped drawer.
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

impl SlotNode {
    pub fn new(kind: SlotKind) -> Self {
        Self {
            kind,
            style: LunariaUiStyle::default(),
            shader: None,
            children: Vec::new(),
        }
    }

    pub fn row() -> Self {
        let mut node = Self::new(SlotKind::Row);
        node.style.display = DisplayMode::Flex as u8;
        node.style.flex_dir = FlexDirection::Row as u8;
        node
    }

    pub fn column() -> Self {
        let mut node = Self::new(SlotKind::Column);
        node.style.display = DisplayMode::Flex as u8;
        node.style.flex_dir = FlexDirection::Column as u8;
        node
    }

    pub fn bento_grid(columns: u32, snap: bool) -> Self {
        let mut node = Self::new(SlotKind::BentoGrid {
            columns: columns.max(1),
            snap,
        });
        node.style.display = DisplayMode::Flex as u8;
        node.style.flex_dir = FlexDirection::Row as u8;
        node.style.flex_wrap = FlexWrap::Wrap as u8;
        node
    }

    pub fn gravity_cluster(attraction: f32, repulsion: f32) -> Self {
        let mut node = Self::new(SlotKind::GravityCluster {
            attraction,
            repulsion,
        });
        node.style.display = DisplayMode::Flex as u8;
        node.style.position = PositionMode::Relative as u8;
        node
    }

    pub fn portal(mode: PortalMode) -> Self {
        let mut node = Self::new(SlotKind::Portal {
            mode,
        });
        node.style.display = DisplayMode::Flex as u8;
        node.style.position = PositionMode::Absolute as u8;
        node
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

    pub fn size(mut self, width: f32, height: f32) -> Self {
        self.style.size = [width, height];
        self
    }

    pub fn min_size(mut self, width: f32, height: f32) -> Self {
        self.style.min_size = [width, height];
        self
    }

    pub fn padding(mut self, all: f32) -> Self {
        self.style.padding = [all, all, all, all];
        self
    }

    pub fn padding_xy(mut self, horizontal: f32, vertical: f32) -> Self {
        self.style.padding = [horizontal, horizontal, vertical, vertical];
        self
    }

    pub fn margin(mut self, all: f32) -> Self {
        self.style.margin = [all, all, all, all];
        self
    }

    pub fn gap(mut self, gap: f32) -> Self {
        self.style.gap = [gap, gap];
        self
    }

    pub fn gap_xy(mut self, width: f32, height: f32) -> Self {
        self.style.gap = [width, height];
        self
    }

    pub fn align_items(mut self, align: AlignItems) -> Self {
        self.style.align_items = align as u8;
        self
    }

    pub fn justify_content(mut self, justify: JustifyContent) -> Self {
        self.style.justify_content = justify as u8;
        self
    }

    pub fn position(mut self, pos: PositionMode) -> Self {
        self.style.position = pos as u8;
        self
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
        let mut styles = Vec::new();
        let mut parents = Vec::new();
        let mut kinds = Vec::new();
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
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn root(&self) -> Option<&LaidOutNode> {
        self.nodes.first()
    }
}

/// Convenience builder for horizontal flex rows.
pub struct Row;

impl Row {
    pub fn build() -> SlotNode {
        SlotNode::row()
    }
}

/// Convenience builder for vertical flex columns.
pub struct Column;

impl Column {
    pub fn build() -> SlotNode {
        SlotNode::column()
    }
}

/// Convenience builder for magnetic bento grids.
pub struct BentoGrid;

impl BentoGrid {
    pub fn build(columns: u32, snap: bool) -> SlotNode {
        SlotNode::bento_grid(columns, snap)
    }
}

/// Convenience builder for unbounded gravity clusters.
pub struct GravityCluster;

impl GravityCluster {
    pub fn build(attraction: f32, repulsion: f32) -> SlotNode {
        SlotNode::gravity_cluster(attraction, repulsion)
    }
}

/// Convenience builder for Z-axis overlay portals.
pub struct Portal;

impl Portal {
    pub fn build(mode: PortalMode) -> SlotNode {
        SlotNode::portal(mode)
    }
}
