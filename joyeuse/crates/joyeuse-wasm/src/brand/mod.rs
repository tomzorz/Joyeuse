// joyeuse/crates/joyeuse-wasm/src/brand/mod.rs
//! Brand module: the palette, its CSS, and the name shown in the corner.
//!
//! The name is one element, `#app-logo`, that moves between a centred loading
//! position, above the connect form, and the header. It is plain text: Joyeuse
//! carries no artwork.

pub mod css;
pub mod palette;

use crate::dom;

/// Positioning / size state applied to `#app-logo` via CSS class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogoState {
    Loading,
    Header,
    Hero,
    Connecting,
}

impl LogoState {
    fn class(self) -> &'static str {
        match self {
            Self::Loading => "logo-loading",
            Self::Header => "logo-header",
            Self::Hero => "logo-hero",
            Self::Connecting => "logo-connecting",
        }
    }

    /// Every CSS class that `class()` may apply. `set_state` iterates this to
    /// clear prior state before applying the new one — keep in sync with the
    /// arms of `class()` above.
    const ALL: &'static [&'static str] = &[
        "logo-loading",
        "logo-header",
        "logo-hero",
        "logo-connecting",
    ];
}

/// Build the name element: "JOYEUSE" and a status line under it (shown while
/// connecting). Starts in the `Loading` state.
///
/// The returned element has `id="app-logo"`. Runtime can mutate its state class
/// via `set_state()`.
pub fn build_logo() -> web_sys::Element {
    let logo = dom::create_div();
    logo.set_id("app-logo");
    dom::set_class(&logo, "app-logo logo-loading");

    let text = dom::create_el("span");
    text.set_id("logo-text");
    dom::set_class(&text, "logo-text");
    dom::set_text(&text, "JOYEUSE");
    dom::append(&logo, &text);

    let status = dom::create_el("span");
    status.set_id("logo-status");
    dom::set_class(&status, "logo-status");
    dom::append(&logo, &status);

    logo
}

/// Apply a state class to the `#app-logo` element.
pub fn set_state(state: LogoState) {
    if let Some(logo) = dom::get_el("app-logo") {
        for cls in LogoState::ALL {
            dom::remove_class(&logo, cls);
        }
        dom::add_class(&logo, state.class());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_state_class_is_cleared_by_set_state() {
        for state in [
            LogoState::Loading,
            LogoState::Header,
            LogoState::Hero,
            LogoState::Connecting,
        ] {
            assert!(LogoState::ALL.contains(&state.class()), "{state:?}");
        }
    }
}
