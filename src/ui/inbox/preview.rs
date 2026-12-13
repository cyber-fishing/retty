//! The list stays in place in the model. Closing a preview restores the same
//! filter and query, including when new receipts arrive during inspection.
use super::*;
use crate::inbox::preview::Content;

fn message(label: &str, color: rune::Color) -> El {
    col()
        .w_full()
        .grow(1.0)
        .center()
        .px(14.0)
        .gap(12.0)
        .child(symbol(&DOCUMENT, 34.0, color))
        .child(
            text(label.to_owned())
                .font(field_font())
                .color(color)
                .wrap_anywhere(),
        )
}

pub(super) fn view(ui: &Ui, state: &AppState, entry: &Entry, content: &Content) -> El {
    let item = &entry.record;
    let file = &item.file;
    let back = button(ui, row())
        .key("preview-back")
        .role("button")
        .label(tr!(ui, "preview.back"))
        .help(tr!(ui, "preview.backHint"))
        .h(34.0)
        .px(6.0)
        .center_y()
        .gap(5.0)
        .radius(6.0)
        .on_press(|s: &mut AppState| s.inbox.preview = None)
        .child(symbol(&LEFT, 18.0, ui.accent))
        .child(
            text(tr!(ui, "inbox.title"))
                .font(type_::LABEL)
                .color(ui.accent),
        );
    const PREVIEW_WIDTH: f32 = 1080.0;
    let header = ui
        .panel
        .heading(PREVIEW_WIDTH)
        .child(back)
        .child(el().grow(1.0))
        .child(actions(ui, state, entry));
    let mut meta = format!(
        "{}   ·   {}   ·   {}",
        item.machine,
        size(file.bytes),
        item.age()
    );
    match content {
        Content::Text {
            truncated: true, ..
        } => meta.push_str(&format!("   ·   {}", tr!(ui, "preview.truncated"))),
        Content::Picture {
            size: [width, height],
            ..
        } => meta.push_str(&format!("   ·   {width} × {height}")),
        _ => {}
    }
    let mut description = row().w_full().gap(12.0).center_y().child(
        col()
            .grow(1.0)
            .min_w(0.0)
            .gap(6.0)
            .child(
                text(file.name.clone())
                    .font(TextStyle::new(20.0, 600.0))
                    .color(ui.foreground)
                    .w_full()
                    .truncate_fade()
                    .help(file.name.clone()),
            )
            .child(
                text(meta.clone())
                    .font(type_::LABEL)
                    .color(ui.muted)
                    .w_full()
                    .truncate_fade()
                    .help(meta),
            ),
    );
    let body = match content {
        Content::Loading => message(tr!(ui, "preview.loading"), ui.muted),
        Content::Unsupported(hint) => message(hint, ui.muted),
        Content::Error(e) => message(e, ui.warning),
        Content::Text { text: source, .. } if source.is_empty() => {
            message(tr!(ui, "preview.empty"), ui.muted)
        }
        Content::Text {
            text: source,
            truncated,
        } => {
            let copy = source.clone();
            description = description.child(text_button(
                ui,
                "preview-copy",
                if *truncated {
                    tr!(ui, "preview.copy")
                } else {
                    tr!(ui, "preview.copyText")
                },
                false,
                move |s, tx| {
                    tx.copy(copy.clone());
                    s.notice = Some(tr!("preview.copied").into());
                },
            ));
            col()
                .key("preview-text")
                .w_full()
                .min_h(0.0)
                .grow(1.0)
                .scroll(rune::ScrollSpec::default())
                .child(
                    col().w_full().px(18.0).py(16.0).child(
                        text(source.clone())
                            .w_full()
                            .font(TextStyle::new(14.0, 400.0).mono().lh(22.0))
                            .color(ui.foreground)
                            .wrap_anywhere()
                            .selectable(true),
                    ),
                )
        }
        Content::Picture { pixels, .. } => el()
            .key("preview-image")
            .grow(1.0)
            .min_h(0.0)
            .w_full()
            .pixels_fit(pixels, rune::SurfaceFit::Fit),
    };
    let hash = file.sha256.clone();
    let id = file.id.to_string();
    let digest = row()
        .w_full()
        .center_y()
        .gap(9.0)
        .child(
            text(tr!(ui, "preview.hash"))
                .font(type_::LABEL)
                .color(ui.muted),
        )
        .child(
            text(hash.clone())
                .min_w(0.0)
                .grow(1.0)
                .font(type_::MONO_CAPTION)
                .color(ui.faint)
                .truncate_fade()
                .help(hash.clone()),
        )
        .child(icon_button(
            ui,
            "preview-digest".into(),
            tr!(ui, "preview.copyHash"),
            "copy",
            move |s, tx| {
                tx.copy(hash.clone());
                s.notice = Some(tr!("preview.copiedHash").into());
            },
        ))
        .child(el().w(1.0).h(14.0).fill(ui.border))
        .child(
            button(ui, row())
                .key("preview-id")
                .role("button")
                .label(tr!(ui, "preview.copyId"))
                .help(tr!(ui, "preview.copyIdHint", id = id))
                .h(24.0)
                .px(6.0)
                .gap(7.0)
                .center_y()
                .radius(5.0)
                .child(
                    text(format!("ID  {}", &id[..8]))
                        .font(type_::MONO_CAPTION)
                        .color(ui.muted),
                )
                .child(symbol(&COPY, 14.0, ui.muted))
                .on_press(move |s: &mut AppState, tx: &mut Tx| {
                    tx.copy(id.clone());
                    s.notice = Some(tr!("preview.copiedId").into());
                }),
        );
    let page = ui
        .panel
        .column(PREVIEW_WIDTH, 16.0)
        .child(header)
        .child(description)
        .child(
            col()
                .w_full()
                .min_h(0.0)
                .flex_basis(0.0)
                .grow(1.0)
                .radius(9.0)
                .clip_rounded(9.0)
                .fill(ui.field_bg)
                .child(body),
        )
        .child(digest);
    present(
        state,
        col()
            .key("inbox-preview")
            .w_full()
            .min_h(0.0)
            .grow(1.0)
            .center()
            .child(page),
        12.0,
        0.0,
    )
}
