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

#[rustfmt::skip]
pub const THEMES: &[Theme] = &[
    TERMINAL,
    // Dark
    palette("tokyo-night",          [0x1a1b26, 0x1f2335, 0x24283b, 0x292e42, 0xc0caf5, 0x565f89, 0xf7768e, 0xff9e64, 0xe0af68, 0x9ece6a, 0x7dcfff, 0x7aa2f7, 0xbb9af7]),
    palette("tokyo-night-storm",    [0x24283b, 0x1f2335, 0x1b1e2d, 0x292e42, 0xc0caf5, 0x565f89, 0xf7768e, 0xff9e64, 0xe0af68, 0x9ece6a, 0x7dcfff, 0x7aa2f7, 0xbb9af7]),
    palette("tokyo-night-moon",     [0x222436, 0x1e2030, 0x191b29, 0x2f334d, 0xc8d3f5, 0x636da6, 0xff757f, 0xff966c, 0xffc777, 0xc3e88d, 0x86e1fc, 0x82aaff, 0xc099ff]),
    palette("catppuccin-mocha",     [0x1e1e2e, 0x181825, 0x313244, 0x45475a, 0xcdd6f4, 0x6c7086, 0xf38ba8, 0xfab387, 0xf9e2af, 0xa6e3a1, 0x89dceb, 0x89b4fa, 0xcba6f7]),
    palette("catppuccin-macchiato", [0x24273a, 0x1e2030, 0x363a4f, 0x494d64, 0xcad3f5, 0x6e738d, 0xed8796, 0xf5a97f, 0xeed49f, 0xa6da95, 0x91d7e3, 0x8aadf4, 0xc6a0f6]),
    palette("catppuccin-frappe",    [0x303446, 0x292c3c, 0x414559, 0x51576d, 0xc6d0f5, 0x737994, 0xe78284, 0xef9f76, 0xe5c890, 0xa6d189, 0x99d1db, 0x8caaee, 0xca9ee6]),
    palette("rose-pine",            [0x191724, 0x1f1d2e, 0x26233a, 0x403d52, 0xe0def4, 0x6e6a86, 0xeb6f92, 0xebbcba, 0xf6c177, 0x31748f, 0x9ccfd8, 0x9ccfd8, 0xc4a7e7]),
    palette("rose-pine-moon",       [0x232136, 0x2a273f, 0x393552, 0x44415a, 0xe0def4, 0x6e6a86, 0xeb6f92, 0xea9a97, 0xf6c177, 0x3e8fb0, 0x9ccfd8, 0x9ccfd8, 0xc4a7e7]),
    palette("kanagawa",             [0x1f1f28, 0x2a2a37, 0x363646, 0x2d4f67, 0xdcd7ba, 0x727169, 0xe46876, 0xffa066, 0xe6c384, 0x98bb6c, 0x7aa89f, 0x7e9cd8, 0x957fb8]),
    palette("kanagawa-dragon",      [0x181616, 0x282727, 0x393836, 0x2d4f67, 0xc5c9c5, 0x737c73, 0xc4746e, 0xb6927b, 0xc4b28a, 0x8a9a7b, 0x8ea4a2, 0x8ba4b0, 0x8992a7]),
    palette("nightfox",             [0x192330, 0x131a24, 0x212e3f, 0x29394f, 0xcdcecf, 0x738091, 0xc94f6d, 0xf4a261, 0xdbc074, 0x81b29a, 0x63cdcf, 0x719cd6, 0x9d79d6]),
    palette("one-dark",             [0x282c34, 0x21252b, 0x31353f, 0x3b3f4c, 0xabb2bf, 0x5c6370, 0xe86671, 0xd19a66, 0xe5c07b, 0x98c379, 0x56b6c2, 0x61afef, 0xc678dd]),
    palette("github-dark",          [0x0d1117, 0x161b22, 0x21262d, 0x30363d, 0xe6edf3, 0x8b949e, 0xff7b72, 0xf0883e, 0xd29922, 0x3fb950, 0x76e3ea, 0x58a6ff, 0xbc8cff]),
    palette("gruvbox",              [0x282828, 0x32302f, 0x3c3836, 0x504945, 0xebdbb2, 0x928374, 0xfb4934, 0xfe8019, 0xfabd2f, 0xb8bb26, 0x8ec07c, 0x83a598, 0xd3869b]),
    palette("gruvbox-material",     [0x282828, 0x32302f, 0x45403d, 0x5a524c, 0xd4be98, 0x928374, 0xea6962, 0xe78a4e, 0xd8a657, 0xa9b665, 0x89b482, 0x7daea3, 0xd3869b]),
    palette("everforest",           [0x2d353b, 0x343f44, 0x3d484d, 0x475258, 0xd3c6aa, 0x859289, 0xe67e80, 0xe69875, 0xdbbc7f, 0xa7c080, 0x83c092, 0x7fbbb3, 0xd699b6]),
    palette("nord",                 [0x2e3440, 0x3b4252, 0x434c5e, 0x4c566a, 0xd8dee9, 0x616e88, 0xbf616a, 0xd08770, 0xebcb8b, 0xa3be8c, 0x88c0d0, 0x81a1c1, 0xb48ead]),
    palette("dracula",              [0x282a36, 0x21222c, 0x343746, 0x44475a, 0xf8f8f2, 0x6272a4, 0xff5555, 0xffb86c, 0xf1fa8c, 0x50fa7b, 0x8be9fd, 0xbd93f9, 0xff79c6]),
    palette("monokai",              [0x272822, 0x2e2f2a, 0x3e3d32, 0x49483e, 0xf8f8f2, 0x75715e, 0xf92672, 0xfd971f, 0xe6db74, 0xa6e22e, 0x66d9ef, 0x66d9ef, 0xae81ff]),
    palette("sonokai",              [0x2c2e34, 0x33353f, 0x3b3e48, 0x414550, 0xe2e2e3, 0x7f8490, 0xfc5d7c, 0xf39660, 0xe7c664, 0x9ed072, 0x76cce0, 0x76cce0, 0xb39df3]),
    palette("ayu-dark",             [0x0b0e14, 0x0f131a, 0x11151c, 0x1b3a5b, 0xbfbdb6, 0x636a72, 0xf07178, 0xff8f40, 0xffb454, 0xaad94c, 0x39bae6, 0x59c2ff, 0xd2a6ff]),
    palette("ayu-mirage",           [0x1f2430, 0x1c212b, 0x171b24, 0x274364, 0xcccac2, 0x6c7a8b, 0xf28779, 0xffad66, 0xffd173, 0xd5ff80, 0x5ccfe6, 0x73d0ff, 0xdfbfff]),
    // Muted is flexoki's tx-2, not its very dim comment color tx-3, since NULLs and types use it.
    palette("flexoki-dark",         [0x100f0f, 0x1c1b1a, 0x282726, 0x343331, 0xcecdc3, 0x878580, 0xd14d41, 0xda702c, 0xd0a215, 0x879a39, 0x3aa99f, 0x4385be, 0x8b7ec8]),
    palette("moonfly",              [0x080808, 0x121212, 0x1c1c1c, 0x323437, 0xc6c6c6, 0x949494, 0xff5d5d, 0xde935f, 0xe3c78a, 0x8cc85f, 0x79dac8, 0x80a0ff, 0xae81ff]),
    palette("cyberdream",           [0x16181a, 0x1e2124, 0x1e2124, 0x3c4048, 0xffffff, 0x7b8496, 0xff6e5e, 0xffbd5e, 0xf1ff5e, 0x5eff6c, 0x5ef1ff, 0x5ea1ff, 0xbd5eff]),
    palette("solarized-dark",       [0x002b36, 0x073642, 0x073642, 0x0a4555, 0x839496, 0x586e75, 0xdc322f, 0xcb4b16, 0xb58900, 0x859900, 0x2aa198, 0x268bd2, 0x6c71c4]),
    // Light
    palette("catppuccin-latte",     [0xeff1f5, 0xe6e9ef, 0xccd0da, 0xbcc0cc, 0x4c4f69, 0x8c8fa1, 0xd20f39, 0xfe640b, 0xdf8e1d, 0x40a02b, 0x04a5e5, 0x1e66f5, 0x8839ef]),
    palette("tokyo-night-day",      [0xe1e2e7, 0xd0d5e3, 0xc1c9df, 0xc4c8da, 0x3760bf, 0x848cb5, 0xf52a65, 0xb15c00, 0x8c6c3e, 0x587539, 0x007197, 0x2e7de9, 0x9854f1]),
    palette("rose-pine-dawn",       [0xfaf4ed, 0xfffaf3, 0xf2e9e1, 0xdfdad9, 0x575279, 0x9893a5, 0xb4637a, 0xd7827e, 0xea9d34, 0x286983, 0x56949f, 0x56949f, 0x907aa9]),
    palette("kanagawa-lotus",       [0xf2ecbc, 0xe7dba0, 0xe4d794, 0xb5cbd2, 0x545464, 0x8a8980, 0xc84053, 0xcc6d00, 0x77713f, 0x6f894e, 0x597b75, 0x4d699b, 0x624c83]),
    palette("dayfox",               [0xf6f2ee, 0xe4dcd4, 0xdbd1dd, 0xd3c7bb, 0x3d2b5a, 0x837a72, 0xa5222f, 0x955f61, 0xac5402, 0x396847, 0x287980, 0x2848a9, 0x6e33ce]),
    palette("one-light",            [0xfafafa, 0xf0f0f0, 0xe6e6e6, 0xdcdcdc, 0x383a42, 0xa0a1a7, 0xe45649, 0xc18401, 0x986801, 0x50a14f, 0x0184bc, 0x4078f2, 0xa626a4]),
    palette("github-light",         [0xffffff, 0xf6f8fa, 0xeaeef2, 0xd0d7de, 0x1f2328, 0x57606a, 0xcf222e, 0x953800, 0x9a6700, 0x116329, 0x1b7c83, 0x0969da, 0x8250df]),
    palette("gruvbox-light",        [0xfbf1c7, 0xf2e5bc, 0xebdbb2, 0xd5c4a1, 0x3c3836, 0x928374, 0x9d0006, 0xaf3a03, 0xb57614, 0x79740e, 0x427b58, 0x076678, 0x8f3f71]),
    palette("everforest-light",     [0xfdf6e3, 0xf4f0d9, 0xefebd4, 0xe6e2cc, 0x5c6a72, 0x939f91, 0xf85552, 0xf57d26, 0xdfa000, 0x8da101, 0x35a77c, 0x3a94c5, 0xdf69ba]),
    palette("ayu-light",            [0xf8f9fa, 0xf3f4f5, 0xe7eaed, 0xd3e1f5, 0x5c6166, 0xabadb1, 0xf07171, 0xfa8d3e, 0xf2ae49, 0x86b300, 0x55b4d4, 0x399ee6, 0xa37acc]),
    palette("flexoki-light",        [0xfffcf0, 0xf2f0e5, 0xe6e4d9, 0xdad8ce, 0x100f0f, 0xb7b5ac, 0xaf3029, 0xbc5215, 0xad8301, 0x66800b, 0x24837b, 0x205ea6, 0x5e409d]),
    palette("cyberdream-light",     [0xffffff, 0xeaeaea, 0xeaeaea, 0xacacac, 0x16181a, 0x7b8496, 0xd11500, 0xd17c00, 0x997b00, 0x008b0c, 0x008c99, 0x0057d1, 0xa018ff]),
    palette("solarized-light",      [0xfdf6e3, 0xeee8d5, 0xeee8d5, 0xe4ddc8, 0x657b83, 0x93a1a1, 0xdc322f, 0xcb4b16, 0xb58900, 0x859900, 0x2aa198, 0x268bd2, 0x6c71c4]),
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
