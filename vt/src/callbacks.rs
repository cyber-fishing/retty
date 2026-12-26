/// Callbacks for [`crate::Parser`].
pub trait Callbacks {
    /// Terminal requested an audible bell (`BEL`).
    fn audible_bell(&mut self, _: &mut crate::Screen) {}

    /// Terminal requested a visual bell (`ESC g`).
    fn visual_bell(&mut self, _: &mut crate::Screen) {}

    /// Terminal requested a resize (`CSI 8 ; rows ; cols t`).
    fn resize(&mut self, _: &mut crate::Screen, _request: (u16, u16)) {}

    /// Terminal set the window icon name (`OSC 1` / `OSC 0`).
    fn set_window_icon_name(&mut self, _: &mut crate::Screen, _icon_name: &[u8]) {}

    /// Terminal set the window title (`OSC 2` / `OSC 0`).
    fn set_window_title(&mut self, _: &mut crate::Screen, _title: &[u8]) {}

    /// Terminal requested writing base64-encoded data to a clipboard (`OSC 52`).
    fn copy_to_clipboard(&mut self, _: &mut crate::Screen, _ty: &[u8], _data: &[u8]) {}

    /// Terminal requested reading from a clipboard (`OSC 52 ; ty ; ?`).
    fn paste_from_clipboard(&mut self, _: &mut crate::Screen, _ty: &[u8]) {}

    /// Terminal received a Kitty graphics command (`APC G ... ST`).
    fn kitty_graphics(&mut self, _: &mut crate::Screen, _data: &[u8]) {}

    /// Terminal received a Sixel image (`DCS params q data ST`).
    fn sixel(&mut self, _: &mut crate::Screen, _params: &[u16], _data: &[u8]) {}

    /// Terminal received an unhandled character (replacement or C1).
    fn unhandled_char(&mut self, _: &mut crate::Screen, _c: char) {}

    /// Terminal received an unhandled C0 control byte.
    fn unhandled_control(&mut self, _: &mut crate::Screen, _b: u8) {}

    /// Terminal received an unhandled escape sequence.
    fn unhandled_escape(
        &mut self,
        _: &mut crate::Screen,
        _i1: Option<u8>,
        _i2: Option<u8>,
        _b: u8,
    ) {
    }

    /// Terminal received a CSI sequence not handled internally.
    fn unhandled_csi(
        &mut self,
        _: &mut crate::Screen,
        _i1: Option<u8>,
        _i2: Option<u8>,
        _params: &[&[u16]],
        _c: char,
    ) {
    }

    /// Terminal received an OSC sequence not handled internally.
    fn unhandled_osc(&mut self, _: &mut crate::Screen, _params: &[&[u8]]) {}

    /// Terminal received a bounded DCS query (`DCS + q ...` or `DCS $ q ...`).
    fn unhandled_dcs(&mut self, _: &mut crate::Screen, _kind: u8, _data: &[u8]) {}

    /// An OSC string was cancelled or exceeded the parser limit.
    fn osc_cancelled(&mut self, _: &mut crate::Screen) {}

    /// Display was cleared or reset.
    fn clear_display(&mut self, _alternate: bool) {}

    /// Whether `on_scroll` inspects the evicted row's `RowContents`. When `false`
    /// (the default), evicted rows are not cloned onto the heap before scrolling.
    const CAPTURE_SCROLL_ROWS: bool = false;

    /// A row was evicted from the top of retained scrollback (or screen if scrollback is 0).
    #[allow(unused_variables)]
    fn on_scroll(&mut self, contents: crate::capture::RowContents<'_>, alternate_screen: bool) {}
}

impl Callbacks for () {}
