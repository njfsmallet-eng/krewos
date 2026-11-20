//! WCAG 2.x contrast of the colour tokens of the one (dark) theme, computed from the shipped CSS.

use krewos_web::styles::APP_CSS_PARTS;

/// Text tokens and the surfaces they are read on.
const TEXT: &[&str] = &["--ink", "--ink-dim", "--glow", "--danger"];
const SURFACES: &[&str] = &[
    "--void",
    "--void-2",
    "--bg-void",
    "--bg-recessed",
    "--bg-canvas",
    "--bg-surface",
    "--bg-active",
];
const AA_NORMAL_TEXT: f64 = 4.5;

fn tokens_css() -> &'static str {
    APP_CSS_PARTS
        .iter()
        .find(|(name, _)| *name == "00_tokens.css")
        .map(|(_, css)| *css)
        .expect("tokens part")
}

/// The `:root` block: the cosmos has a single, dark theme.
fn theme() -> &'static str {
    let css = tokens_css();
    let at = css.find(":root {").expect(":root tokens");
    &css[at..at + css[at..].find('}').expect("end of :root")]
}

fn hex_token(block: &str, token: &str) -> [u8; 3] {
    let key = format!("{token}: #");
    let at = block.find(&key).unwrap_or_else(|| panic!("{token} as hex")) + key.len();
    let hex = &block[at..at + 6];
    let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).expect("hex digit");
    [byte(0), byte(2), byte(4)]
}

fn relative_luminance([r, g, b]: [u8; 3]) -> f64 {
    let channel = |c: u8| {
        let c = f64::from(c) / 255.0;
        if c <= 0.039_28 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
}

fn contrast(a: [u8; 3], b: [u8; 3]) -> f64 {
    let (la, lb) = (relative_luminance(a), relative_luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

#[test]
fn luminance_matches_the_wcag_reference_points() {
    assert!((contrast([0, 0, 0], [255, 255, 255]) - 21.0).abs() < 1e-9);
    assert!((contrast([118, 118, 118], [255, 255, 255]) - 4.54).abs() < 0.01);
}

#[test]
fn every_text_token_reaches_aa_on_every_surface() {
    let block = theme();
    let mut failures = Vec::new();
    {
        for text in TEXT {
            for surface in SURFACES {
                let ratio = contrast(hex_token(block, text), hex_token(block, surface));
                if ratio < AA_NORMAL_TEXT {
                    failures.push(format!("{text} on {surface} = {ratio:.2}"));
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "below {AA_NORMAL_TEXT}:1: {failures:?}"
    );
}
