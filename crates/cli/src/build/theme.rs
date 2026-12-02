//! Turns image/theme into every themed file in the image: the GRUB menu, the
//! Plymouth splash, foot's and tmux's configuration. Pictures are drawn here as
//! SVG and rendered to PNG with rsvg-convert at build time.
//!
//! The boot screens share one layout (agentboot_core::layout), centred on the
//! screen so it holds at any resolution. GRUB positions use the same offsets as
//! the Plymouth script, so the avatar does not move when one hands over.

use agentboot_core::layout::*;
use agentboot_core::theme::{rgb, Theme};

const W: f64 = 1920.0;
const H: f64 = 1080.0; // backgrounds are drawn at 1080p; GRUB crops and Plymouth scales to the screen

/// Small deterministic PRNG so the sky is the same on every build.
struct Rng(u32);
impl Rng {
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        self.0 as f64 / 4_294_967_296.0
    }
}

/// The night sky in macp.sh's style: a gradient to a lit horizon and a field of
/// star characters (· + * ✦) in blue, amber, mint and pale gold, clear behind
/// the avatar, wordmark and menu. `thin` > 0 keeps a subset of the same stars in
/// the same places (the splash), dim ones first.
pub fn sky_svg(t: &Theme, thin: f64) -> String {
    let c = &t.colours;
    let mut r = Rng(19);
    let (cell, line) = (12.6, 22.5);
    let cols = (W / cell).ceil() as u32;
    let rows = (H / line).ceil() as u32;
    let clear = (
        W / 2.0 - 270.0,
        W / 2.0 + 270.0,
        H / 2.0 - 215.0,
        H / 2.0 + 225.0,
    );
    let keep = |x: u32, y: u32, rank: f64| {
        thin == 0.0
            || ((x.wrapping_mul(73_856_093) ^ y.wrapping_mul(19_349_663)) % 1000) as f64 / 1000.0
                >= thin * rank
    };
    let mut out = String::new();
    for y in 0..rows {
        for x in 0..cols {
            let v = r.next();
            let dim = if r.next() < 0.5 {
                "#7f95d6"
            } else {
                c.muted.as_str()
            };
            let (px, py) = (x as f64 * cell, (y as f64 + 0.8) * line);
            if px > clear.0 && px < clear.1 && py > clear.2 && py < clear.3 {
                continue;
            }
            let d = 0.075 * (1.0 - y as f64 / rows as f64) + 0.02;
            let (glyph, colour, op, rank) = if v < d * 0.05 {
                (
                    if v < d * 0.015 { "✦" } else { "*" },
                    c.star.as_str(),
                    1.0,
                    0.3,
                )
            } else if v < d * 0.18 {
                ("+", c.mint.as_str(), 0.7, 0.8)
            } else if v < d * 0.28 {
                ("+", c.warning.as_str(), 0.6, 0.8)
            } else if v < d {
                ("·", dim, 0.55, 1.0)
            } else {
                continue;
            };
            if !keep(x, y, rank) {
                continue;
            }
            out += &format!(
                r#"<text x="{px:.1}" y="{py:.1}" fill="{colour}" fill-opacity="{op}">{glyph}</text>"#
            );
        }
    }
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{W}" height="{H}" viewBox="0 0 {W} {H}">
<defs><linearGradient id="sky" x1="0" y1="0" x2="0" y2="1">
  <stop offset="0" stop-color="{n}"/><stop offset="0.55" stop-color="{n}"/>
  <stop offset="0.75" stop-color="{nr}"/><stop offset="1" stop-color="{nh}"/>
</linearGradient></defs>
<rect width="100%" height="100%" fill="url(#sky)"/>
<g font-family="{mono}" font-size="17">{out}</g>
</svg>"#,
        n = c.night,
        nr = c.night_raised,
        nh = c.night_horizon,
        mono = t.fonts.mono
    )
}

/// The mascot as macp.sh shows it: the square artwork clipped to a circle, with a faint ring and glow.
pub fn mascot_svg(t: &Theme, artwork: &str) -> String {
    let start = artwork.find('>').map(|i| i + 1).unwrap_or(0);
    let end = artwork.rfind("</svg>").unwrap_or(artwork.len());
    let inner = &artwork[start..end];
    let view_box = artwork
        .split("viewBox=\"")
        .nth(1)
        .and_then(|s| s.split('"').next())
        .unwrap_or("0 0 1000 1000");
    let m = &t.colours.mint;
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1200 1200">
<defs>
  <clipPath id="disc"><circle cx="600" cy="600" r="500"/></clipPath>
  <radialGradient id="halo"><stop offset="0.78" stop-color="{m}" stop-opacity="0.16"/><stop offset="1" stop-color="{m}" stop-opacity="0"/></radialGradient>
</defs>
<circle cx="600" cy="600" r="600" fill="url(#halo)"/>
<g clip-path="url(#disc)"><svg x="100" y="100" width="1000" height="1000" viewBox="{view_box}">{inner}</svg></g>
<circle cx="600" cy="600" r="512" fill="none" stroke="{m}" stroke-opacity="0.22" stroke-width="10"/>
</svg>"#
    )
}

/// The menu's selected row: a mint bar, as GRUB's three-piece pixmap (west, centre, east).
pub fn select_svgs(t: &Theme) -> Vec<(&'static str, String)> {
    let h = 30;
    let svg = |w: u32, body: String| {
        format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}">{body}</svg>"#)
    };
    let m = &t.colours.mint;
    vec![
        (
            "select_w",
            svg(
                4,
                format!(r#"<rect x="2" width="2" height="{h}" fill="{m}"/>"#),
            ),
        ),
        (
            "select_c",
            svg(4, format!(r#"<rect width="4" height="{h}" fill="{m}"/>"#)),
        ),
        (
            "select_e",
            svg(4, format!(r#"<rect width="2" height="{h}" fill="{m}"/>"#)),
        ),
    ]
}

/// The wordmark rendered in Google Sans Flex (SIL OFL) at build time, sized to
/// WORDMARK_HEIGHT. "agentboot" splits ink/mint; a custom title renders in ink.
pub fn wordmark_svg(t: &Theme) -> (String, u32) {
    let c = &t.colours;
    let h = WORDMARK_HEIGHT;
    let w = if t.title == "agentboot" {
        160
    } else {
        ((t.title.chars().count() as u32) * 20).max(80)
    };
    let text = if t.title == "agentboot" {
        format!(
            r#"<tspan fill="{}">agent</tspan><tspan fill="{}">boot</tspan>"#,
            c.ink, c.mint
        )
    } else {
        format!(r#"<tspan fill="{}">{}</tspan>"#, c.ink, t.title)
    };
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">
<text x="{}" y="28" text-anchor="middle" font-family="{}" font-size="34" font-weight="600" letter-spacing="-1.2">{text}</text>
</svg>"#,
        w / 2,
        t.fonts.sans
    );
    (svg, w)
}

/// The caption under the splash ("starting up"): plain muted text. It had a
/// pill behind it, like macp.sh's sky caption, but the pill was wider than the
/// text and GRUB's countdown under Secure Boot falls back to a font we can't
/// size for, so both captions are now text only.
pub fn caption_svg(t: &Theme, text: &str) -> String {
    let (w, h) = (CAPTION_WIDTH, CAPTION_HEIGHT);
    let c = &t.colours;
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}">
<text x="{}" y="{}" text-anchor="middle" font-family="{}" font-size="14" fill="{}">{text}</text>
</svg>"#,
        w / 2,
        h / 2 + 5,
        t.fonts.sans,
        c.muted
    )
}

/// The comet loading bar at one position: the head (✦) at `head`, its tail
/// reaching back to the start and fading like a comet's (* + : ·), dim dust
/// ahead. `bright` picks the head's twinkle frame.
pub fn comet_svg(t: &Theme, head: usize, n: usize, bright: bool) -> String {
    let c = &t.colours;
    let cell = 13.0;
    let mut out = String::new();
    for i in 0..n {
        let x = i as f64 * cell + cell / 2.0;
        if i == head {
            let look = if bright {
                r#"filter="url(#glow)""#
            } else {
                r#"fill-opacity="0.8""#
            };
            out += &format!(
                r#"<text x="{x}" y="22" text-anchor="middle" fill="{}" {look}>✦</text>"#,
                c.star
            );
        } else if i > head {
            out += &format!(
                r#"<text x="{x}" y="22" text-anchor="middle" fill="{}" fill-opacity="0.35">·</text>"#,
                c.faint
            );
        } else {
            let f = if head == 0 {
                0.0
            } else {
                1.0 - (head - i) as f64 / head as f64
            };
            let (ch, col) = if f > 0.85 {
                ("*", &c.star)
            } else if f > 0.6 {
                ("+", &c.mint)
            } else if f > 0.3 {
                (":", &c.mint_deep)
            } else {
                ("·", &c.muted)
            };
            out += &format!(
                r#"<text x="{x}" y="22" text-anchor="middle" fill="{col}" fill-opacity="{:.2}">{ch}</text>"#,
                0.25 + f * 0.75
            );
        }
    }
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="30">
<defs><filter id="glow" x="-1" y="-1" width="3" height="3"><feGaussianBlur stdDeviation="2.5" result="b"/><feMerge><feMergeNode in="b"/><feMergeNode in="SourceGraphic"/></feMerge></filter></defs>
<g font-family="{}" font-size="19">{out}</g></svg>"#,
        n as f64 * cell,
        t.fonts.mono
    )
}

/// The GRUB theme. Font names come in because GRUB refers to a font by the name
/// stored inside its .pf2 file, which only grub-mkfont knows.
/// Format: https://www.gnu.org/software/grub/manual/grub/html_node/Theme-file-format.html
pub fn grub_theme(t: &Theme, menu_font: &str, caption_font: &str, wordmark_width: u32) -> String {
    let c = &t.colours;
    format!(
        r#"# Generated by agentboot (crates/cli/src/build/theme.rs)
title-text: ""
desktop-image: "background.png"
desktop-image-scale-method: "crop"
desktop-color: "{night}"
terminal-font: "{menu_font}"
# GRUB shows its terminal while it loads Linux. It resets a terminal placed off
# screen to its default centred box, so put it where the countdown sits: while
# Linux loads, only the pill area changes and the sky stays.
terminal-left: "50%-{cap_half}"
terminal-top: "100%-{cap_bottom}"
terminal-width: "{cap_w}"
terminal-height: "{cap_h}"
terminal-border: "0"

+ image {{
  top = 50%{avatar_top}
  left = 50%-{avatar_half}
  width = {avatar}
  height = {avatar}
  file = "mascot.png"
}}

+ image {{
  top = 50%+{wordmark_top}
  left = 50%-{wm_half}
  width = {wordmark_width}
  height = {wordmark_h}
  file = "wordmark.png"
}}

+ boot_menu {{
  top = 50%+{menu_top}
  left = 50%-{menu_half}
  width = {menu_w}
  height = 120
  item_font = "{menu_font}"
  selected_item_font = "{menu_font}"
  item_color = "{ink}"
  selected_item_color = "{night}"
  item_height = 30
  item_padding = 10
  item_spacing = 4
  icon_width = 0
  icon_height = 0
  item_icon_space = 0
  selected_item_pixmap_style = "select_*.png"
  scrollbar = false
}}

+ progress_bar {{
  id = "__timeout__"
  top = 100%-{cap_bottom}
  left = 50%-{cap_half}
  width = {cap_w}
  height = {cap_h}
  # No images exist for these, so GRUB draws no bar: only the text, which it
  # hides with the bar when the countdown stops (a label's text would only blank).
  bar_style = "none_*.png"
  highlight_style = "none_*.png"
  text = "starting in %d s"
  font = "{caption_font}"
  text_color = "{muted}"
}}
"#,
        night = c.night,
        ink = c.ink,
        muted = c.muted,
        avatar = AVATAR,
        avatar_half = AVATAR / 2,
        avatar_top = AVATAR_TOP,
        wordmark_top = WORDMARK_TOP,
        wordmark_h = WORDMARK_HEIGHT,
        wm_half = wordmark_width / 2,
        menu_top = MENU_TOP,
        menu_w = MENU_WIDTH,
        menu_half = MENU_WIDTH / 2,
        cap_w = CAPTION_WIDTH,
        cap_h = CAPTION_HEIGHT,
        cap_half = CAPTION_WIDTH / 2,
        cap_bottom = CAPTION_FROM_BOTTOM,
    )
}

fn plymouth_colour(hex: &str) -> String {
    let (r, g, b) = rgb(hex);
    format!(
        "{:.3}, {:.3}, {:.3}",
        r as f64 / 255.0,
        g as f64 / 255.0,
        b as f64 / 255.0
    )
}

/// The Plymouth splash: the thinned sky, the avatar where GRUB had it, the comet
/// sweeping across with its head twinkling, and the caption.
/// Script API: https://www.freedesktop.org/wiki/Software/Plymouth/Scripts/
pub fn plymouth_files(t: &Theme) -> Vec<(String, String)> {
    let night = plymouth_colour(&t.colours.night);
    let theme_file = format!(
        "[Plymouth Theme]\nName={title}\nDescription={title} boot splash\nModuleName=script\n\n[script]\nImageDir=/usr/share/plymouth/themes/{name}\nScriptFile=/usr/share/plymouth/themes/{name}/{name}.script\n",
        title = t.title,
        name = t.name
    );
    let script = format!(
        r#"# Generated by agentboot (crates/cli/src/build/theme.rs)
# Linux can switch graphics drivers part-way through boot, which blanks the
# screen and may change its size. Plymouth only redraws what changes, so the
# layout is redone when the size changes and re-set now and then, so the whole
# scene is painted again rather than just the moving comet.
Window.SetBackgroundTopColor({night});
Window.SetBackgroundBottomColor({night});

sky_image = Image("background.png");
mascot_image = Image("mascot.png");
# The caption says what is happening: Plymouth runs this script at shutdown
# and reboot too. GetMode() gives boot, shutdown, reboot, updates or
# system-upgrade (src/plugins/splash/script/script-lib-plymouth.c); the last
# two show the boot caption.
mode = Plymouth.GetMode();
if (mode != "reboot" && mode != "shutdown") mode = "boot";
caption_image = Image("caption-" + mode + ".png");
frames = {frames};
for (i = 0; i < frames; i++) {{
  bright[i] = Image("comet-" + i + "-a.png");
  dim[i] = Image("comet-" + i + "-b.png");
}}
sky = Sprite();
mascot = Sprite();
caption = Sprite();
comet = Sprite();
laid_w = 0;
laid_h = 0;

fun layout() {{
  w = Window.GetWidth();
  h = Window.GetHeight();
  # the sky fills the screen keeping its proportions, cropped like GRUB's
  sx = w / sky_image.GetWidth();
  sy = h / sky_image.GetHeight();
  scale = sx;
  if (sy > sx) scale = sy;
  sky.SetImage(sky_image.Scale(sky_image.GetWidth() * scale, sky_image.GetHeight() * scale));
  sky.SetPosition((w - sky_image.GetWidth() * scale) / 2, (h - sky_image.GetHeight() * scale) / 2, -10);
  mascot.SetImage(mascot_image);
  mascot.SetPosition(w / 2 - {avatar_half}, h / 2 - {avatar_up}, 1);
  caption.SetImage(caption_image);
  caption.SetPosition(w / 2 - caption_image.GetWidth() / 2, h - {cap_bottom}, 1);
  comet.SetPosition(w / 2 - bright[0].GetWidth() / 2, h / 2 + {comet_top}, 2);
  laid_w = w;
  laid_h = h;
}}
layout();

# The comet sweeps rather than showing progress: Plymouth's progress is an
# estimate from earlier boots' durations (/var/lib/plymouth/boot-duration),
# which a live stick never has, and the splash ends when the kiosk starts, so
# a progress bar stopped about a fifth of the way.
ticks = 0;

fun refresh_cb() {{
  ticks++;
  if (Window.GetWidth() != laid_w || Window.GetHeight() != laid_h || ticks % 50 == 0) layout();
  # one sweep about every 2.5 s at Plymouth's 50 refreshes a second
  i = Math.Int(ticks * frames / 125) % frames;
  # the head twinkles: bright most of the time, dimmer for a moment
  if (Math.Int(ticks / 8) % 5 == 0) comet.SetImage(dim[i]);
  else comet.SetImage(bright[i]);
}}
Plymouth.SetRefreshFunction(refresh_cb);
"#,
        frames = COMET_CELLS,
        avatar_half = AVATAR / 2,
        avatar_up = -AVATAR_TOP,
        cap_bottom = CAPTION_FROM_BOTTOM,
        comet_top = COMET_TOP,
    );
    vec![
        (format!("{}.plymouth", t.name), theme_file),
        (format!("{}.script", t.name), script),
    ]
}

/// foot, the terminal the live session runs full screen. https://codeberg.org/dnkl/foot/src/branch/master/foot.ini
///
/// `line-height` makes each cell exactly twice as tall as it is wide, so the
/// half-block logo (two square pixels per cell, `logo.txt`) keeps its shape.
/// JetBrains Mono's advance is 600 of 1000 units, so a 2:1 cell needs a line
/// height of 1.2 × the font size; its own metrics give 1.32 (ascender 1020,
/// descender 300), which stretched the logo's pixels to 10 × 12 at size 13.
/// Points, not pixels, so the ratio holds at any DPI. foot 1.16 (Ubuntu 24.04)
/// takes points or a px suffix: https://manpages.ubuntu.com/manpages/noble/man5/foot.ini.5.html
pub fn foot_ini(t: &Theme) -> String {
    let c = &t.colours;
    let hex = |s: &str| s.trim_start_matches('#').to_string();
    let regular: Vec<String> = t
        .terminal
        .ansi
        .iter()
        .take(8)
        .enumerate()
        .map(|(i, v)| format!("regular{i}={}", hex(v)))
        .collect();
    let bright: Vec<String> = t
        .terminal
        .ansi
        .iter()
        .skip(8)
        .enumerate()
        .map(|(i, v)| format!("bright{i}={}", hex(v)))
        .collect();
    let line_height = f64::from(t.terminal.font_size) * 1.2;
    format!(
        "# Generated by agentboot\n[main]\nshell=/usr/local/bin/ab-session\nfont={}:size={}\nline-height={line_height:.2}\npad=24x20 center\nterm=foot\n\n[bell]\nvisual=no\n\n[cursor]\nstyle=beam\nblink=yes\ncolor={} {}\n\n[colors]\nalpha=1.0\nbackground={}\nforeground={}\nselection-background={}\nselection-foreground={}\n{}\n{}\n",
        t.terminal.font,
        t.terminal.font_size,
        hex(&c.night),
        hex(&c.mint),
        hex(&c.night),
        hex(&c.ink),
        hex(&c.mint_deep),
        hex(&c.night),
        regular.join("\n"),
        bright.join("\n")
    )
}

/// tmux: a quiet status line in the theme, mouse on, focus events for Claude Code, every new window a login shell.
pub fn tmux_conf(t: &Theme) -> String {
    let c = &t.colours;
    format!(
        r##"# Generated by agentboot
set -g default-terminal "tmux-256color"
set -ga terminal-overrides ",foot:RGB,xterm-256color:RGB"
set -g default-command "bash -l"
set -g mouse on
set -g history-limit 50000
set -g escape-time 10
set -g base-index 1
# windows keep their numbers: one per F key
set -g renumber-windows off
set -g allow-passthrough on
set -g focus-events on

set -g status-position bottom
set -g status-style "bg={nr},fg={muted}"
set -g status-left " #[fg={mint},bold]{title}#[default]  "
set -g status-left-length 40
# ab-status --line ends with the time and its zone (see status.rs)
set -g status-right "#(ab-status --line) "
set -g status-right-length 80
set -g status-interval 5
# F1 menu, F2 Claude Code, F3 shell, without the prefix; the bar names the keys
bind -n F1 select-window -t :1
bind -n F2 select-window -t :2
bind -n F3 select-window -t :3
set -g window-status-format " F#I #W "
set -g window-status-current-format "#[bg={mint},fg={night},bold] F#I #W #[default]"
# Text mode (the kernel's console, 16 colours) shows mint on night as grey on
# green: there the current window is reversed instead.
if-shell "grep -qw ab.console=text /proc/cmdline" "set -g window-status-current-format '#[reverse,bold] F#I #W #[default]'"
set -g pane-border-style "fg={faint}"
set -g pane-active-border-style "fg={mint}"
set -g message-style "bg={mint},fg={night}"
set -g mode-style "bg={md},fg={night}"
"##,
        nr = c.night_raised,
        muted = c.muted,
        mint = c.mint,
        title = t.title,
        night = c.night,
        faint = c.faint,
        md = c.mint_deep
    )
}
