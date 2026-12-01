//! Color themes, picked with space u C (LazyVim's colorscheme picker) or :colorscheme, like sqlit's theme screen.

use ratatui::style::Color;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The colors the UI uses, by role.
pub struct Theme {
    pub name: &'static str,
    /// Painted behind everything; Reset keeps the terminal's own.
    pub bg: Color,
    pub fg: Color,
    /// Focused borders, column names, the explorer badge.
    pub accent: Color,
    pub muted: Color,
    /// Folders, key names, the running-query timer.
    pub warn: Color,
    pub ok: Color,
    pub error: Color,
    /// Visual-mode badge and which-key groups.
    pub special: Color,
    pub normal: Color,
    /// Text on colored badges.
    pub on_badge: Color,
    pub key_bg: Color,
    pub header_bg: Color,
    pub stripe_bg: Color,
    pub row_bg: Color,
    pub int: Color,
    pub float: Color,
    pub decimal: Color,
    /// Negative numbers and false.
    pub negative: Color,
    pub time: Color,
    pub interval: Color,
    pub uuid: Color,
    pub json: Color,
}

/// The terminal's own colors: what sqlterm looked like before themes.
const TERMINAL: Theme = Theme {
    name: "terminal",
    bg: Color::Reset,
    fg: Color::Reset,
    accent: Color::Cyan,
    muted: Color::DarkGray,
    warn: Color::Yellow,
    ok: Color::Green,
    error: Color::Red,
    special: Color::Magenta,
    normal: Color::Blue,
    on_badge: Color::Black,
    key_bg: Color::Gray,
    header_bg: Color::Indexed(236),
    stripe_bg: Color::Indexed(235),
    row_bg: Color::Indexed(238),
    int: Color::Indexed(111),
    float: Color::Indexed(117),
    decimal: Color::Indexed(114),
    negative: Color::Indexed(210),
    time: Color::Indexed(222),
    interval: Color::Indexed(216),
    uuid: Color::Indexed(141),
    json: Color::Indexed(150),
};

const fn rgb(hex: u32) -> Color {
    Color::Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

/// A theme from its palette: background, stripe, surface, highlight, foreground, muted,
/// then red, orange, yellow, green, cyan, blue, purple.
const fn palette(name: &'static str, p: [u32; 13]) -> Theme {
    let [bg, stripe, surface, highlight, fg, muted, red, orange, yellow, green, cyan, blue, purple] = p;
    Theme {
        name,
        bg: rgb(bg),
        fg: rgb(fg),
        accent: rgb(cyan),
        muted: rgb(muted),
        warn: rgb(yellow),
        ok: rgb(green),
        error: rgb(red),
        special: rgb(purple),
        normal: rgb(blue),
        on_badge: rgb(bg),
        key_bg: rgb(muted),
        header_bg: rgb(surface),
        stripe_bg: rgb(stripe),
        row_bg: rgb(highlight),
        int: rgb(blue),
        float: rgb(cyan),
        decimal: rgb(green),
        negative: rgb(red),
        time: rgb(yellow),
        interval: rgb(orange),
        uuid: rgb(purple),
        json: rgb(green),
    }
}

// Colors marked "Contrast:" were changed from the upstream scheme so every pair sqlterm draws passes WCAG 2
// (see the readable_contrast test): a shade from the scheme's own published palette where one passes ("upstream"),
// otherwise the same hue and chroma with only OKLCH lightness moved.
#[rustfmt::skip]
pub const THEMES: &[Theme] = &[
    TERMINAL,
    // Dark
    // Contrast: muted 565f89→737aa2 (upstream).
    palette("tokyo-night",          [0x1a1b26, 0x1f2335, 0x24283b, 0x292e42, 0xc0caf5, 0x737aa2, 0xf7768e, 0xff9e64, 0xe0af68, 0x9ece6a, 0x7dcfff, 0x7aa2f7, 0xbb9af7]),
    // Contrast: muted 565f89→737aa2 (upstream), highlight 292e42→2b3145.
    palette("tokyo-night-storm",    [0x24283b, 0x1f2335, 0x1b1e2d, 0x2b3145, 0xc0caf5, 0x737aa2, 0xf7768e, 0xff9e64, 0xe0af68, 0x9ece6a, 0x7dcfff, 0x7aa2f7, 0xbb9af7]),
    // Contrast: muted 636da6→828bb8 (upstream).
    palette("tokyo-night-moon",     [0x222436, 0x1e2030, 0x191b29, 0x2f334d, 0xc8d3f5, 0x828bb8, 0xff757f, 0xff966c, 0xffc777, 0xc3e88d, 0x86e1fc, 0x82aaff, 0xc099ff]),
    // Contrast: muted 6c7086→9399b2 (upstream).
    palette("catppuccin-mocha",     [0x1e1e2e, 0x181825, 0x313244, 0x45475a, 0xcdd6f4, 0x9399b2, 0xf38ba8, 0xfab387, 0xf9e2af, 0xa6e3a1, 0x89dceb, 0x89b4fa, 0xcba6f7]),
    // Contrast: muted 6e738d→a5adcb (upstream).
    palette("catppuccin-macchiato", [0x24273a, 0x1e2030, 0x363a4f, 0x494d64, 0xcad3f5, 0xa5adcb, 0xed8796, 0xf5a97f, 0xeed49f, 0xa6da95, 0x91d7e3, 0x8aadf4, 0xc6a0f6]),
    // Contrast: muted 737994→a5adce (upstream), red e78284→fec6c6.
    palette("catppuccin-frappe",    [0x303446, 0x292c3c, 0x414559, 0x51576d, 0xc6d0f5, 0xa5adce, 0xfec6c6, 0xef9f76, 0xe5c890, 0xa6d189, 0x99d1db, 0x8caaee, 0xca9ee6]),
    // Contrast: muted 6e6a86→8b87a5, green 31748f→60a2be.
    palette("rose-pine",            [0x191724, 0x1f1d2e, 0x26233a, 0x403d52, 0xe0def4, 0x8b87a5, 0xeb6f92, 0xebbcba, 0xf6c177, 0x60a2be, 0x9ccfd8, 0x9ccfd8, 0xc4a7e7]),
    // Contrast: muted 6e6a86→908ca9, green 3e8fb0→4898ba.
    palette("rose-pine-moon",       [0x232136, 0x2a273f, 0x393552, 0x44415a, 0xe0def4, 0x908ca9, 0xeb6f92, 0xea9a97, 0xf6c177, 0x4898ba, 0x9ccfd8, 0x9ccfd8, 0xc4a7e7]),
    // Contrast: muted 727169→9e9b93 (upstream), red e46876→fea5ab, purple 957fb8→b8b4d0 (upstream).
    palette("kanagawa",             [0x1f1f28, 0x2a2a37, 0x363646, 0x2d4f67, 0xdcd7ba, 0x9e9b93, 0xfea5ab, 0xffa066, 0xe6c384, 0x98bb6c, 0x7aa89f, 0x7e9cd8, 0xb8b4d0]),
    // Contrast: muted 737c73→9e9b93 (upstream), red c4746e→feada6, green 8a9a7b→8f9f7f, purple 8992a7→949fb5 (upstream).
    palette("kanagawa-dragon",      [0x181616, 0x282727, 0x393836, 0x2d4f67, 0xc5c9c5, 0x9e9b93, 0xfeada6, 0xb6927b, 0xc4b28a, 0x8f9f7f, 0x8ea4a2, 0x8ba4b0, 0x949fb5]),
    // Contrast: muted 738091→768394, red c94f6d→d35876.
    palette("nightfox",             [0x192330, 0x131a24, 0x212e3f, 0x29394f, 0xcdcecf, 0x768394, 0xd35876, 0xf4a261, 0xdbc074, 0x81b29a, 0x63cdcf, 0x719cd6, 0x9d79d6]),
    // Contrast: muted 5c6370→838a98.
    palette("one-dark",             [0x282c34, 0x21252b, 0x31353f, 0x3b3f4c, 0xabb2bf, 0x838a98, 0xe86671, 0xd19a66, 0xe5c07b, 0x98c379, 0x56b6c2, 0x61afef, 0xc678dd]),
    palette("github-dark",          [0x0d1117, 0x161b22, 0x21262d, 0x30363d, 0xe6edf3, 0x8b949e, 0xff7b72, 0xf0883e, 0xd29922, 0x3fb950, 0x76e3ea, 0x58a6ff, 0xbc8cff]),
    // Contrast: muted 928374→a49586, red fb4934→feb1a3.
    palette("gruvbox",              [0x282828, 0x32302f, 0x3c3836, 0x504945, 0xebdbb2, 0xa49586, 0xfeb1a3, 0xfe8019, 0xfabd2f, 0xb8bb26, 0x8ec07c, 0x83a598, 0xd3869b]),
    // Contrast: muted 928374→afa090, fg d4be98→dbc49e, red ea6962→ffb8b1, orange e78a4e→e98c50, purple d3869b→da8ca1.
    palette("gruvbox-material",     [0x282828, 0x32302f, 0x45403d, 0x5a524c, 0xdbc49e, 0xafa090, 0xffb8b1, 0xe98c50, 0xd8a657, 0xa9b665, 0x89b482, 0x7daea3, 0xda8ca1]),
    // Contrast: muted 859289→9da9a0 (upstream), red e67e80→fec9c8.
    palette("everforest",           [0x2d353b, 0x343f44, 0x3d484d, 0x475258, 0xd3c6aa, 0x9da9a0, 0xfec9c8, 0xe69875, 0xdbbc7f, 0xa7c080, 0x83c092, 0x7fbbb3, 0xd699b6]),
    // Contrast: muted 616e88→97a6c2, red bf616a→fec1c4, orange d08770→df957d, blue 81a1c1→89a9c9, purple b48ead→c19aba.
    palette("nord",                 [0x2e3440, 0x3b4252, 0x434c5e, 0x4c566a, 0xd8dee9, 0x97a6c2, 0xfec1c4, 0xdf957d, 0xebcb8b, 0xa3be8c, 0x88c0d0, 0x89a9c9, 0xc19aba]),
    // Contrast: muted 6272a4→8293c7, red ff5555→fe5e5c.
    palette("dracula",              [0x282a36, 0x21222c, 0x343746, 0x44475a, 0xf8f8f2, 0x8293c7, 0xfe5e5c, 0xffb86c, 0xf1fa8c, 0x50fa7b, 0x8be9fd, 0xbd93f9, 0xff79c6]),
    // Contrast: muted 75715e→999581, red f92672→fe5685.
    palette("monokai",              [0x272822, 0x2e2f2a, 0x3e3d32, 0x49483e, 0xf8f8f2, 0x999581, 0xfe5685, 0xfd971f, 0xe6db74, 0xa6e22e, 0x66d9ef, 0x66d9ef, 0xae81ff]),
    // Contrast: muted 7f8490→8c929e.
    palette("sonokai",              [0x2c2e34, 0x33353f, 0x3b3e48, 0x414550, 0xe2e2e3, 0x8c929e, 0xfc5d7c, 0xf39660, 0xe7c664, 0x9ed072, 0x76cce0, 0x76cce0, 0xb39df3]),
    // Contrast: muted 636a72→7c838b.
    palette("ayu-dark",             [0x0b0e14, 0x0f131a, 0x11151c, 0x1b3a5b, 0xbfbdb6, 0x7c838b, 0xf07178, 0xff8f40, 0xffb454, 0xaad94c, 0x39bae6, 0x59c2ff, 0xd2a6ff]),
    // Contrast: muted 6c7a8b→808fa0.
    palette("ayu-mirage",           [0x1f2430, 0x1c212b, 0x171b24, 0x274364, 0xcccac2, 0x808fa0, 0xf28779, 0xffad66, 0xffd173, 0xd5ff80, 0x5ccfe6, 0x73d0ff, 0xdfbfff]),
    // Muted is flexoki's tx-2, not its very dim comment color tx-3, since NULLs and types use it.
    // Contrast: red d14d41→f89a8a (upstream).
    palette("flexoki-dark",         [0x100f0f, 0x1c1b1a, 0x282726, 0x343331, 0xcecdc3, 0x878580, 0xf89a8a, 0xda702c, 0xd0a215, 0x879a39, 0x3aa99f, 0x4385be, 0x8b7ec8]),
    palette("moonfly",              [0x080808, 0x121212, 0x1c1c1c, 0x323437, 0xc6c6c6, 0x949494, 0xff5d5d, 0xde935f, 0xe3c78a, 0x8cc85f, 0x79dac8, 0x80a0ff, 0xae81ff]),
    // Contrast: muted 7b8496→828b9e.
    palette("cyberdream",           [0x16181a, 0x1e2124, 0x1e2124, 0x3c4048, 0xffffff, 0x828b9e, 0xff6e5e, 0xffbd5e, 0xf1ff5e, 0x5eff6c, 0x5ef1ff, 0x5ea1ff, 0xbd5eff]),
    // Contrast: fg 839496→93a1a1 (upstream), muted 586e75→839496 (upstream), highlight 0a4555→011f28, red dc322f→ff564d, orange cb4b16→d0501d, purple 6c71c4→6d73c6.
    palette("solarized-dark",       [0x002b36, 0x073642, 0x073642, 0x011f28, 0x93a1a1, 0x839496, 0xff564d, 0xd0501d, 0xb58900, 0x859900, 0x2aa198, 0x268bd2, 0x6d73c6]),
    // Light
    // Contrast: muted 8c8fa1→656778, fg 4c4f69→494c66, red d20f39→d00a38, orange fe640b→b64401, yellow df8e1d→975c02, green 40a02b→1f7603, cyan 04a5e5→016f9c, blue 1e66f5→155eec, purple 8839ef→8737ed.
    palette("catppuccin-latte",     [0xeff1f5, 0xe6e9ef, 0xccd0da, 0xbcc0cc, 0x494c66, 0x656778, 0xd00a38, 0xb64401, 0x975c02, 0x1f7603, 0x016f9c, 0x155eec, 0x8737ed]),
    // Contrast: muted 848cb5→666d94, fg 3760bf→274eab, red f52a65→980138, orange b15c00→ab5901, yellow 8c6c3e→89693b, blue 2e7de9→1a6cd6, purple 9854f1→8c46e3, cyan 007197→046c91.
    palette("tokyo-night-day",      [0xe1e2e7, 0xd0d5e3, 0xc1c9df, 0xc4c8da, 0x274eab, 0x666d94, 0x980138, 0xab5901, 0x89693b, 0x587539, 0x046c91, 0x1a6cd6, 0x8c46e3]),
    // Contrast: muted 9893a5→7e7a8b, orange d7827e→b76562, yellow ea9d34→ad6d01, cyan 56949f→3b7984, blue 56949f→1d5f69, purple 907aa9→8873a1.
    palette("rose-pine-dawn",       [0xfaf4ed, 0xfffaf3, 0xf2e9e1, 0xdfdad9, 0x575279, 0x7e7a8b, 0xb4637a, 0xb76562, 0xad6d01, 0x286983, 0x3b7984, 0x1d5f69, 0x8873a1]),
    // Contrast: muted 8a8980→716e61 (upstream), fg 545464→49443c (upstream), red c84053→c34043 (upstream), orange cc6d00→a75904, yellow 77713f→746e3c, green 6f894e→384f13, cyan 597b75→4e6f69.
    palette("kanagawa-lotus",       [0xf2ecbc, 0xe7dba0, 0xe4d794, 0xb5cbd2, 0x49443c, 0x716e61, 0xc34043, 0xa75904, 0x746e3c, 0x384f13, 0x4e6f69, 0x4d699b, 0x624c83]),
    // Contrast: muted 837a72→776e66.
    palette("dayfox",               [0xf6f2ee, 0xe4dcd4, 0xdbd1dd, 0xd3c7bb, 0x3d2b5a, 0x776e66, 0xa5222f, 0x955f61, 0xac5402, 0x396847, 0x287980, 0x2848a9, 0x6e33ce]),
    // Contrast: muted a0a1a7→7a7b81, red e45649→d94c40, orange c18401→a87202, green 50a14f→3b8d3b, blue 4078f2→3f76f0, cyan 0184bc→077bae.
    palette("one-light",            [0xfafafa, 0xf0f0f0, 0xe6e6e6, 0xdcdcdc, 0x383a42, 0x7a7b81, 0xd94c40, 0xa87202, 0x986801, 0x3b8d3b, 0x077bae, 0x3f76f0, 0xa626a4]),
    palette("github-light",         [0xffffff, 0xf6f8fa, 0xeaeef2, 0xd0d7de, 0x1f2328, 0x57606a, 0xcf222e, 0x953800, 0x9a6700, 0x116329, 0x1b7c83, 0x0969da, 0x8250df]),
    // Contrast: muted 928374→665c54 (upstream), yellow b57614→976001, green 79740e→757004, cyan 427b58→3f7855.
    palette("gruvbox-light",        [0xfbf1c7, 0xf2e5bc, 0xebdbb2, 0xd5c4a1, 0x3c3836, 0x665c54, 0x9d0006, 0xaf3a03, 0x976001, 0x757004, 0x3f7855, 0x076678, 0x8f3f71]),
    // Contrast: muted 939f91→708089 (upstream), fg 5c6a72→56635f (upstream), red f85552→e84545, orange f57d26→cd6100, yellow dfa000→a77700, green 8da101→768706, cyan 35a77c→04815b, blue 3a94c5→2b88b8, purple df69ba→c955a5.
    palette("everforest-light",     [0xfdf6e3, 0xf4f0d9, 0xefebd4, 0xe6e2cc, 0x56635f, 0x708089, 0xe84545, 0xcd6100, 0xa77700, 0x768706, 0x04815b, 0x2b88b8, 0xc955a5]),
    // Contrast: muted abadb1→7d7f83, red f07171→d25658, orange fa8d3e→c76301, yellow f2ae49→ae7302, green 86b300→618304, cyan 55b4d4→057c9a, blue 399ee6→1485cb, purple a37acc→956cbd.
    palette("ayu-light",            [0xf8f9fa, 0xf3f4f5, 0xe7eaed, 0xd3e1f5, 0x5c6166, 0x7d7f83, 0xd25658, 0xc76301, 0xae7302, 0x618304, 0x057c9a, 0x1485cb, 0x956cbd]),
    // Contrast: muted b7b5ac→6f6e69 (upstream), yellow ad8301→8e6b01 (upstream), cyan 24837b→1c6c66 (upstream).
    palette("flexoki-light",        [0xfffcf0, 0xf2f0e5, 0xe6e4d9, 0xdad8ce, 0x100f0f, 0x6f6e69, 0xaf3029, 0xbc5215, 0x8e6b01, 0x66800b, 0x1c6c66, 0x205ea6, 0x5e409d]),
    // Contrast: muted 7b8496→525a6b, red d11500→b51100, orange d17c00→844d03, yellow 997b00→6e5801, green 008b0c→016907, cyan 008c99→02646d, blue 0057d1→0053c9, purple a018ff→8704da.
    palette("cyberdream-light",     [0xffffff, 0xeaeaea, 0xeaeaea, 0xacacac, 0x16181a, 0x525a6b, 0xb51100, 0x844d03, 0x6e5801, 0x016907, 0x02646d, 0x0053c9, 0x8704da]),
    // Contrast: fg 657b83→50656d, muted 93a1a1→657b83 (upstream), yellow b58900→9e7807, green 859900→697902, cyan 2aa198→007f78, blue 268bd2→1a83ca.
    palette("solarized-light",      [0xfdf6e3, 0xeee8d5, 0xeee8d5, 0xe4ddc8, 0x50656d, 0x657b83, 0xdc322f, 0xcb4b16, 0x9e7807, 0x697902, 0x007f78, 0x1a83ca, 0x6c71c4]),
];

static CURRENT: AtomicUsize = AtomicUsize::new(0);

pub fn get() -> &'static Theme {
    &THEMES[CURRENT.load(Ordering::Relaxed).min(THEMES.len() - 1)]
}

pub fn index() -> usize {
    CURRENT.load(Ordering::Relaxed)
}

pub fn set(i: usize) {
    CURRENT.store(i.min(THEMES.len() - 1), Ordering::Relaxed);
}

pub fn find(name: &str) -> Option<usize> {
    let name = name.trim().to_lowercase().replace([' ', '_'], "-");
    THEMES.iter().position(|t| t.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_themes_by_loose_name() {
        assert_eq!(find("Tokyo Night"), Some(1));
        assert_eq!(find("terminal"), Some(0));
        assert_eq!(find("nope"), None);
        let mut names: Vec<_> = THEMES.iter().map(|t| t.name).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), THEMES.len());
    }
}

#[cfg(test)]
mod contrast_tests {
    use super::*;

    fn lum(c: Color) -> f64 {
        let Color::Rgb(r, g, b) = c else { unreachable!("palette themes are RGB") };
        let lin = |v: u8| {
            let v = v as f64 / 255.0;
            if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
    }

    fn contrast(a: Color, b: Color) -> f64 {
        let (x, y) = (lum(a), lum(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    /// WCAG 2 contrast for every text/background pair the app paints: body text 4.5:1, secondary text and data
    /// colors 3:1, badge text 4.5:1 on the accent and 3:1 on the mode colors; the selected row stays visible.
    #[test]
    fn readable_contrast() {
        let mut fails = vec![];
        for t in &THEMES[1..] {
            let data = [t.error, t.interval, t.warn, t.ok, t.accent, t.normal, t.special];
            let mut pairs = vec![];
            for b in [t.bg, t.stripe_bg, t.header_bg, t.row_bg] {
                pairs.extend([("fg", t.fg, b, 4.5), ("muted", t.muted, b, 3.0)]);
            }
            for c in data {
                pairs.extend([("data", c, t.bg, 3.0), ("data", c, t.stripe_bg, 3.0), ("data", c, t.row_bg, 3.0)]);
            }
            pairs.push(("accent on header", t.accent, t.header_bg, 3.0));
            pairs.push(("badge on accent", t.on_badge, t.accent, 4.5));
            for c in [t.key_bg, t.error, t.warn, t.ok, t.normal, t.special] {
                pairs.push(("badge", t.on_badge, c, 3.0));
            }
            pairs.push(("selected row vs bg", t.row_bg, t.bg, 1.12));
            for (what, a, b, min) in pairs {
                let r = contrast(a, b);
                if r < min {
                    fails.push(format!("{} {what}: {a:?} on {b:?} = {r:.2} < {min}", t.name));
                }
            }
        }
        assert!(fails.is_empty(), "{} pairs below WCAG:\n{}", fails.len(), fails.join("\n"));
    }
}
