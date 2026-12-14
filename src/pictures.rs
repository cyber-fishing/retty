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

impl Cache {
    pub fn draw(&self, mut body: El, items: &[Picture], cell: f32, line_height: f32) -> El {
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
            let idx = textures
                .iter()
                .position(|(old, _)| Arc::ptr_eq(bitmap, old))
                .unwrap_or_else(|| {
                    let data = Pixels::from_rgba(bitmap.width, bitmap.height, bitmap.rgba.clone());
                    textures.push((bitmap.clone(), data));
                    textures.len() - 1
                });
            body = body.child(
                el().motion(Spring::NONE)
                    .absolute(f32::from(p.col) * cell, p.row as f32 * line_height)
                    .size(f32::from(p.cols) * cell, f32::from(p.rows) * line_height)
                    .pixels(&textures[idx].1),
            );
        }
        body
    }
}
