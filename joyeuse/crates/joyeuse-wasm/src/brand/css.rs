// joyeuse/crates/joyeuse-wasm/src/brand/css.rs
//! Palette-driven CSS: `:root` vars and the name element's states.
//!
//! `css()` returns a complete stylesheet fragment that `style::inject()`
//! concatenates with the component CSS.

use super::palette;

pub fn css() -> String {
    format!(
        r#"
:root {{
  --accent: {accent};
  --accent-hover: {accent_hover};
  --accent-r: {ar};
  --accent-g: {ag};
  --accent-b: {ab};
}}
/* Matinee gold. data-theme wins over the OS query so the Settings control is
   authoritative; the OS query only applies when no data-theme is set. */
[data-theme='light'] {{
  --accent: {accent_light};
  --accent-hover: {accent_hover_light};
  --accent-r: {alr};
  --accent-g: {alg};
  --accent-b: {alb};
}}
@media (prefers-color-scheme: light) {{
  :root:not([data-theme]) {{
    --accent: {accent_light};
    --accent-hover: {accent_hover_light};
    --accent-r: {alr};
    --accent-g: {alg};
    --accent-b: {alb};
  }}
}}

/* ── The name ── */
.app-logo {{
    position: fixed;
    z-index: 100;
    display: flex;
    align-items: center;
    pointer-events: none;
    transition: top 0.5s cubic-bezier(.4,0,.2,1),
                left 0.5s cubic-bezier(.4,0,.2,1),
                opacity 0.4s ease;
}}
.logo-text {{
    font-weight: 300; letter-spacing: 4px;
    text-transform: uppercase; white-space: nowrap;
    transition: opacity 0.3s ease, font-size 0.5s cubic-bezier(.4,0,.2,1);
}}
.logo-status {{
    font-size: 12px; color: var(--text-muted);
    letter-spacing: 2px; opacity: 0;
    transition: opacity 0.3s ease;
}}
.logo-connecting .logo-status {{ opacity: 1; }}

/* Loading state: centered, hidden until the app takes over */
.logo-loading {{
    top: 50%; left: 50%;
    transform: translate(-50%, -50%);
    flex-direction: column; gap: 12px;
}}
.logo-loading .logo-text {{ font-size: 16px; opacity: 0; }}

/* Header state: top-left, inline */
.logo-header {{
    top: calc(12px + env(safe-area-inset-top, 0px));
    left: max(16px, calc((100vw - 1200px) / 2 + 16px));
    margin: 0;
    flex-direction: row; gap: 10px;
}}
.logo-header .logo-text {{ font-size: 16px; opacity: 1; line-height: 32px; }}

/* Hero state: above the connect form, status below */
.logo-hero, .logo-connecting {{
    top: 80px; left: 50%;
    transform: translateX(-50%);
    margin: 0;
    flex-direction: column; align-items: center; gap: 14px;
}}
.logo-hero .logo-text, .logo-connecting .logo-text {{ font-size: 20px; opacity: 1; }}

/* Desktop: the fixed left rail owns the leftmost 96px, so the header name is
   shifted right to clear it and stay aligned with the shifted header content. */
@media (min-width: 641px) {{
    .logo-header {{
        left: max(calc(96px + 16px), calc((100vw - 1200px) / 2 + 96px + 16px));
    }}
}}
"#,
        accent = palette::ACCENT,
        accent_hover = palette::ACCENT_HOVER,
        accent_light = palette::ACCENT_LIGHT,
        accent_hover_light = palette::ACCENT_HOVER_LIGHT,
        ar = palette::ACCENT_R,
        ag = palette::ACCENT_G,
        ab = palette::ACCENT_B,
        alr = palette::ACCENT_LIGHT_R,
        alg = palette::ACCENT_LIGHT_G,
        alb = palette::ACCENT_LIGHT_B,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn css_contains_palette_values() {
        let out = css();
        assert!(
            out.contains(&format!("--accent: {}", palette::ACCENT)),
            "dark accent var missing"
        );
        assert!(
            out.contains("[data-theme='light']"),
            "data-theme light override block missing"
        );
        assert!(
            out.contains(":root:not([data-theme])"),
            "OS query should be scoped to :root:not([data-theme])"
        );
        assert!(
            out.contains(&format!("--accent: {}", palette::ACCENT_LIGHT)),
            "light accent var missing"
        );
        assert!(
            out.contains(&format!("--accent-r: {}", palette::ACCENT_R)),
            "accent R component missing"
        );
        assert!(
            out.contains(&format!("--accent-r: {}", palette::ACCENT_LIGHT_R)),
            "light accent R component missing"
        );
    }

    #[test]
    fn css_styles_every_name_state() {
        let out = css();
        for selector in [
            ".app-logo",
            ".logo-loading",
            ".logo-header",
            ".logo-hero",
            ".logo-connecting",
        ] {
            assert!(out.contains(selector), "{selector} missing");
        }
    }
}
