//! Keep Rune pixel handles stable across adjacent frames. The cache belongs to
//! the session, not the parser (managed viewports replace their parser).
use crate::graphics::{Bitmap, Picture};
use rune::{El, Pixels, Spring, el};
use std::{cell::RefCell, sync::Arc};

#[derive(Default)]
pub(crate) struct Cache {
    pub remote: Vec<Picture>,
    textures: RefCell<Vec<(Arc<Bitmap>, Pixels)>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Placement {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
    image_left: f32,
    image_top: f32,
    image_width: f32,
    image_height: f32,
}

/// Clip in display space, not in whole terminal rows. The nested element keeps
/// the original scale while its parent exposes only the viewport intersection.
fn placement(
    picture: &Picture,
    cell: f32,
    line_height: f32,
    viewport: (u16, u16),
    row_shift: u16,
) -> Option<Placement> {
    let (image_width, image_height) = picture.display_size(cell, line_height)?;
    let image_left = f32::from(picture.col) * cell;
    let image_top = (picture.row as f32 - f32::from(row_shift)) * line_height;
    let viewport_width = f32::from(viewport.1) * cell;
    let viewport_height = f32::from(viewport.0) * line_height;
    let left = image_left.max(0.0);
    let top = image_top.max(0.0);
    let right = (image_left + image_width).min(viewport_width);
    let bottom = (image_top + image_height).min(viewport_height);
    let width = right - left;
    let height = bottom - top;
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return None;
    }
    Some(Placement {
        left,
        top,
        width,
        height,
        image_left: image_left - left,
        image_top: image_top - top,
        image_width,
        image_height,
    })
}

impl Cache {
    pub fn draw(
        &self,
        mut body: El,
        items: &[Picture],
        cell: f32,
        line_height: f32,
        viewport: (u16, u16),
        row_shift: u16,
    ) -> El {
        let mut textures = self.textures.borrow_mut();
        textures.retain(|(old, _)| {
            items
                .iter()
                .any(|p| p.bitmap.as_ref().is_some_and(|b| Arc::ptr_eq(b, old)))
        });
        if items.is_empty() {
            return body;
        }
        body = body.clip_rounded(0.);
        for p in items {
            let Some(bitmap) = p.bitmap.as_ref() else {
                continue;
            };
            let Some(rect) = placement(p, cell, line_height, viewport, row_shift) else {
                continue;
            };
            let idx = textures
                .iter()
                .position(|(old, _)| Arc::ptr_eq(bitmap, old))
                .unwrap_or_else(|| {
                    let data = Pixels::from_rgba(bitmap.width, bitmap.height, bitmap.rgba.clone());
                    textures.push((bitmap.clone(), data));
                    textures.len() - 1
                });
            body = body.child(
                el().key(format!("terminal-picture-{}", p.serial))
                    .motion(Spring::NONE)
                    .absolute(rect.left, rect.top)
                    .size(rect.width, rect.height)
                    .clip_rounded(0.)
                    .child(
                        el().motion(Spring::NONE)
                            .absolute(rect.image_left, rect.image_top)
                            .size(rect.image_width, rect.image_height)
                            .pixels(&textures[idx].1),
                    ),
            );
        }
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graphics::PictureLayout;

    fn picture(row: i32, col: u16, layout: PictureLayout) -> Picture {
        Picture {
            serial: 1,
            row,
            col,
            cols: 9,
            rows: 3,
            layout,
            bitmap: Some(Arc::new(Bitmap {
                width: 72,
                height: 48,
                rgba: vec![255; 72 * 48 * 4],
            })),
        }
    }

    #[test]
    fn automatic_size_tracks_real_cell_metrics_at_one_and_two_times_zoom() {
        let picture = picture(
            0,
            0,
            PictureLayout {
                auto_width: true,
                auto_height: true,
                ..PictureLayout::default()
            },
        );
        assert_eq!(picture.display_size(8.0, 16.0), Some((72.0, 48.0)));
        assert_eq!(picture.display_size(16.0, 32.0), Some((72.0, 48.0)));
        let shifted = placement(&picture, 16.0, 32.0, (2, 5), 1).unwrap();
        assert_eq!((shifted.top, shifted.image_top), (0.0, -32.0));
        let clipped = placement(&picture, 16.0, 32.0, (2, 5), 0).unwrap();
        assert_eq!((clipped.width, clipped.height), (72.0, 48.0));
        assert_eq!((clipped.image_width, clipped.image_height), (72.0, 48.0));
    }

    #[test]
    fn explicit_cells_scale_with_zoom_and_aspect_fit_does_not_distort() {
        let cells = picture(0, 0, PictureLayout::default());
        assert_eq!(cells.display_size(8.0, 16.0), Some((72.0, 48.0)));
        assert_eq!(cells.display_size(16.0, 32.0), Some((144.0, 96.0)));

        let fitted = picture(
            0,
            0,
            PictureLayout {
                preserve_aspect: true,
                ..PictureLayout::default()
            },
        );
        assert_eq!(fitted.display_size(8.0, 16.0), Some((72.0, 48.0)));
        let mut wide = fitted.clone();
        wide.cols = 18;
        assert_eq!(wide.display_size(8.0, 16.0), Some((72.0, 48.0)));
    }

    #[test]
    fn one_automatic_axis_preserves_source_aspect_ratio() {
        let picture = picture(
            0,
            0,
            PictureLayout {
                auto_height: true,
                ..PictureLayout::default()
            },
        );
        assert_eq!(picture.display_size(10.0, 20.0), Some((90.0, 60.0)));
    }

    #[test]
    fn partial_scroll_and_pane_edges_clip_pixels_without_rescaling() {
        let p = picture(-1, 8, PictureLayout::default());
        let rect = placement(&p, 10.0, 20.0, (4, 10), 0).unwrap();
        assert_eq!((rect.left, rect.top), (80.0, 0.0));
        assert_eq!((rect.width, rect.height), (20.0, 40.0));
        assert_eq!((rect.image_left, rect.image_top), (0.0, -20.0));
        assert_eq!((rect.image_width, rect.image_height), (90.0, 60.0));

        assert!(placement(&p, 10.0, 20.0, (1, 8), 0).is_none());
        let above = picture(-4, 0, PictureLayout::default());
        assert!(placement(&above, 10.0, 20.0, (4, 10), 0).is_none());
    }

    #[test]
    fn invalid_metrics_do_not_create_non_finite_layouts() {
        let picture = picture(0, 0, PictureLayout::default());
        assert!(placement(&picture, 0.0, 20.0, (4, 10), 0).is_none());
        assert!(placement(&picture, f32::NAN, 20.0, (4, 10), 0).is_none());
    }
}
