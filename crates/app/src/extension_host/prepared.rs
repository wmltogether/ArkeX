// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Immutable, render-ready extension view state prepared at view update boundaries.
//!
//! Keeping prepared table rows, selection membership sets, and decoded `RenderImage`s outside
//! `ExtensionWindow::render` avoids per-frame `Vec` cloning, row scanning, and RGBA channel
//! swaps on the UI thread.

use std::collections::HashSet;
use std::sync::Arc;

use arke_extension_api::{
    ImageFormat as ExtensionImage, ImagePreview, SemanticIcon, SplitAxis, TableRow, TextRole,
    TreeNode, ViewNode, WindowView,
};
use gpui::{Image, ImageFormat as GpuiImageFormat, RenderImage};

pub(super) struct PreparedWindow {
    pub(super) view: WindowView,
    pub(super) content: PreparedNode,
}

impl PreparedWindow {
    pub(super) fn from_view(mut view: WindowView) -> Self {
        let content = std::mem::replace(&mut view.content, ViewNode::Spacer);
        let content = PreparedNode::from_view_node(content);
        Self { view, content }
    }
}

pub(super) enum PreparedNode {
    Row {
        children: Vec<Self>,
    },
    Column {
        children: Vec<Self>,
    },
    Split {
        axis: SplitAxis,
        fraction: f32,
        first: Box<Self>,
        second: Box<Self>,
    },
    Tree {
        id: String,
        nodes: Arc<[TreeNode]>,
    },
    Table(PreparedTable),
    Image(PreparedImage),
    Text {
        text: String,
        role: TextRole,
    },
    Spacer,
    Divider,
}

pub(super) struct PreparedTable {
    pub(super) id: String,
    pub(super) columns: Arc<[String]>,
    pub(super) rows: Arc<[TableRow]>,
    pub(super) selected: Option<u64>,
    pub(super) selection: Arc<HashSet<u64>>,
}

pub(super) enum PreparedImage {
    Empty,
    Encoded(Arc<Image>),
    Render {
        image: Arc<RenderImage>,
        width: u32,
        height: u32,
    },
    Unavailable,
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DragEntry {
    pub(super) id: u64,
    pub(super) name: gpui::SharedString,
    pub(super) is_directory: bool,
}

impl PreparedNode {
    pub(super) fn from_view_node(node: ViewNode) -> Self {
        match node {
            ViewNode::Row { children } => Self::Row {
                children: children.into_iter().map(Self::from_view_node).collect(),
            },
            ViewNode::Column { children } => Self::Column {
                children: children.into_iter().map(Self::from_view_node).collect(),
            },
            ViewNode::Split {
                axis,
                fraction,
                first,
                second,
            } => Self::Split {
                axis,
                fraction,
                first: Box::new(Self::from_view_node(*first)),
                second: Box::new(Self::from_view_node(*second)),
            },
            ViewNode::Tree { id, nodes } => Self::Tree {
                id,
                nodes: Arc::from(nodes),
            },
            ViewNode::Table {
                id,
                columns,
                rows,
                selected,
                selection,
            } => Self::Table(PreparedTable {
                id,
                columns: Arc::from(columns),
                rows: Arc::from(rows),
                selected,
                selection: Arc::new(selection.into_iter().collect()),
            }),
            ViewNode::Image { state } => Self::Image(PreparedImage::from_preview(state)),
            ViewNode::Text { text, role } => Self::Text { text, role },
            ViewNode::Spacer => Self::Spacer,
            ViewNode::Divider => Self::Divider,
        }
    }

    /// Consumes this prepared tree and hands each owned GPU `RenderImage` to `visit` so the
    /// window can evict replaced textures from its sprite atlas.
    pub(super) fn drain_render_images(self, mut visit: impl FnMut(Arc<RenderImage>)) {
        self.drain_render_images_into(&mut visit);
    }

    fn drain_render_images_into(self, visit: &mut impl FnMut(Arc<RenderImage>)) {
        match self {
            Self::Row { children } | Self::Column { children } => {
                for child in children {
                    child.drain_render_images_into(visit);
                }
            }
            Self::Split { first, second, .. } => {
                first.drain_render_images_into(visit);
                second.drain_render_images_into(visit);
            }
            Self::Image(PreparedImage::Render { image, .. }) => visit(image),
            Self::Tree { .. }
            | Self::Table(_)
            | Self::Image(_)
            | Self::Text { .. }
            | Self::Spacer
            | Self::Divider => {}
        }
    }
}

impl PreparedImage {
    fn from_preview(state: ImagePreview) -> Self {
        match state {
            ImagePreview::Empty => Self::Empty,
            ImagePreview::Ready { bytes, format } => {
                let format = match format {
                    ExtensionImage::Png => GpuiImageFormat::Png,
                    ExtensionImage::Jpeg => GpuiImageFormat::Jpeg,
                    ExtensionImage::Bmp => GpuiImageFormat::Bmp,
                };
                Self::Encoded(Arc::new(Image::from_bytes(format, bytes)))
            }
            ImagePreview::Rgba {
                width,
                height,
                pixels,
            } => {
                let Some(mut buffer) = image::RgbaImage::from_raw(width, height, pixels) else {
                    return Self::Unavailable;
                };
                // GPUI RenderImage expects BGRA pixel order on Apple/DirectX targets; swap once
                // during view preparation instead of per frame.
                let raw: &mut [u8] = buffer.as_mut();
                for pixel in raw.as_chunks_mut::<4>().0 {
                    pixel.swap(0, 2);
                }
                let image = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
                Self::Render {
                    image,
                    width,
                    height,
                }
            }
            ImagePreview::Native { .. } => Self::Unavailable,
            ImagePreview::Error(error) => Self::Error(error),
        }
    }
}

pub(super) fn table<'a>(node: &'a PreparedNode, control: &str) -> Option<&'a PreparedTable> {
    match node {
        PreparedNode::Table(table) if table.id == control => Some(table),
        PreparedNode::Row { children } | PreparedNode::Column { children } => {
            children.iter().find_map(|child| table(child, control))
        }
        PreparedNode::Split { first, second, .. } => {
            table(first, control).or_else(|| table(second, control))
        }
        _ => None,
    }
}

pub(super) fn table_mut<'a>(
    node: &'a mut PreparedNode,
    control: &str,
) -> Option<&'a mut PreparedTable> {
    match node {
        PreparedNode::Table(table) if table.id == control => Some(table),
        PreparedNode::Row { children } | PreparedNode::Column { children } => children
            .iter_mut()
            .find_map(|child| table_mut(child, control)),
        PreparedNode::Split { first, second, .. } => {
            table_mut(first, control).or_else(|| table_mut(second, control))
        }
        _ => None,
    }
}

pub(super) fn table_selection(
    rows: &[TableRow],
    selected: &HashSet<u64>,
    item: u64,
    anchor: Option<u64>,
    additive: bool,
    range: bool,
) -> Vec<u64> {
    let clicked = rows.iter().position(|row| row.id == item);
    let anchor = anchor.and_then(|anchor| rows.iter().position(|row| row.id == anchor));
    let interval = if range {
        clicked.zip(anchor).map(|(a, b)| a.min(b)..=a.max(b))
    } else {
        None
    };
    rows.iter()
        .enumerate()
        .filter_map(|(index, row)| {
            let keep = if let Some(interval) = &interval {
                interval.contains(&index) || (additive && selected.contains(&row.id))
            } else if additive {
                selected.contains(&row.id) ^ (row.id == item)
            } else {
                row.id == item
            };
            keep.then_some(row.id)
        })
        .collect()
}

/// Builds the ordered drag payload lazily when a drag begins, matching row display order.
pub(super) fn drag_entries_for_row(
    rows: &[TableRow],
    selected: Option<u64>,
    selection: &HashSet<u64>,
    row_id: u64,
) -> Vec<DragEntry> {
    let selected_row = selection.contains(&row_id) || Some(row_id) == selected;
    rows.iter()
        .filter(|candidate| {
            if selected_row {
                selection.contains(&candidate.id) || Some(candidate.id) == selected
            } else {
                candidate.id == row_id
            }
        })
        .map(|candidate| DragEntry {
            id: candidate.id,
            name: candidate
                .cells
                .first()
                .cloned()
                .map_or_else(gpui::SharedString::default, gpui::SharedString::from),
            is_directory: matches!(candidate.icon, SemanticIcon::Folder),
        })
        .collect()
}
