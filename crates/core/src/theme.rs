//! The look, from `image/theme/theme.json`, and the terminal logo from
//! `image/theme/logo.txt`: pixel art drawn with half-block characters (two
//! pixels per character cell, each in true colour), the way Claude Code draws
//! its mark. Stars in the logo are characters on the sky, in macp.sh's glyphs.
//!
//! logo.txt pixels: s sky, m mint, k eye (shows the terminal background),
//! * bright star, + mint star, , dim dot. Rows come in pairs.

use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Colours {
    pub night: String,
    pub night_raised: String,
    pub night_horizon: String,
    pub ink: String,
    pub muted: String,
    pub faint: String,
    pub mint: String,
    pub mint_deep: String,
    pub star: String,
    pub success: String,
    pub warning: String,
    pub danger: String,
    pub logo_sky: String,
}

impl Default for Colours {
    fn default() -> Self {
        let s = |v: &str| v.to_string();
        Colours {
            night: s("#0b1124"),
            night_raised: s("#121a33"),
            night_horizon: s("#1f2d56"),
            ink: s("#e9fff6"),
            muted: s("#9aa8cc"),
            faint: s("#5b6890"),
            mint: s("#a6fad6"),
            mint_deep: s("#5cbf9c"),
            star: s("#fff7d6"),
            success: s("#7ee2a8"),
            warning: s("#f5d06b"),
            danger: s("#ff8a8a"),
            logo_sky: s("#26386b"),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Terminal {
    pub font: String,
    pub font_size: u32,
    pub ansi: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Fonts {
    pub mono: String,
    pub sans: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Theme {
    pub name: String,
    pub title: String,
    pub colours: Colours,
    pub terminal: Terminal,
    pub fonts: Fonts,
    pub mascot: String,
    pub logo: String,
}

/// "#rrggbb" to (r, g, b).
pub fn rgb(hex: &str) -> (u8, u8, u8) {
    let n = u32::from_str_radix(hex.trim_start_matches('#'), 16).unwrap_or(0xffffff);
    ((n >> 16) as u8, (n >> 8) as u8, n as u8)
}

pub fn fg(hex: &str, s: &str) -> String {
    let (r, g, b) = rgb(hex);
    format!("\x1b[38;2;{r};{g};{b}m{s}\x1b[39m")
}

pub fn bg(hex: &str, s: &str) -> String {
    let (r, g, b) = rgb(hex);
    format!("\x1b[48;2;{r};{g};{b}m{s}\x1b[49m")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    pub fg: Option<String>,
    pub bg: Option<String>,
}

pub fn parse_logo(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect()
}

pub fn render_logo(rows: &[String], c: &Colours) -> Vec<Vec<Cell>> {
    let star = |p: char| -> Option<(char, &str)> {
        match p {
            '*' => Some(('*', c.star.as_str())),
            '+' => Some(('+', c.mint.as_str())),
            ',' => Some(('·', c.muted.as_str())),
            _ => None,
        }
    };
    let pixel = |p: char| -> Option<String> {
        match p {
            's' => Some(c.logo_sky.clone()),
            'm' => Some(c.mint.clone()),
            _ if star(p).is_some() => Some(c.logo_sky.clone()),
            _ => None,
        }
    };
    let is_sky = |p: char| p == 's' || star(p).is_some();
    let grid: Vec<Vec<char>> = rows.iter().map(|r| r.chars().collect()).collect();
    let mut out = Vec::new();
    let mut y = 0;
    while y < grid.len() {
        let mut line = Vec::new();
        for x in 0..grid[y].len() {
            let a = grid[y][x];
            let b = grid
                .get(y + 1)
                .and_then(|r| r.get(x))
                .copied()
                .unwrap_or('.');
            if let Some((ch, colour)) = star(a).or(star(b)) {
                if is_sky(a) && is_sky(b) {
                    line.push(Cell {
                        ch,
                        fg: Some(colour.to_string()),
                        bg: Some(c.logo_sky.clone()),
                    });
                    continue;
                }
            }
            let (top, bot) = (pixel(a), pixel(b));
            line.push(match (top, bot) {
                (None, None) => Cell {
                    ch: ' ',
                    fg: None,
                    bg: None,
                },
                (None, Some(b)) => Cell {
                    ch: '▄',
                    fg: Some(b),
                    bg: None,
                },
                (Some(t), None) => Cell {
                    ch: '▀',
                    fg: Some(t),
                    bg: None,
                },
                (Some(t), Some(b)) => Cell {
                    ch: '▀',
                    fg: Some(t),
                    bg: Some(b),
                },
            });
        }
        out.push(line);
        y += 2;
    }
    out
}

pub fn logo_ansi(cells: &[Vec<Cell>]) -> Vec<String> {
    cells
        .iter()
        .map(|line| {
            let mut s = String::new();
            for cell in line {
                if let Some(f) = &cell.fg {
                    let (r, g, b) = rgb(f);
                    s += &format!("\x1b[38;2;{r};{g};{b}m");
                }
                if let Some(b2) = &cell.bg {
                    let (r, g, b) = rgb(b2);
                    s += &format!("\x1b[48;2;{r};{g};{b}m");
                }
                s.push(cell.ch);
                s += "\x1b[0m";
            }
            s
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logo_has_half_the_rows() {
        let rows = parse_logo("ss*s\nssss\nmkkm\nmmmm\n");
        let cells = render_logo(&rows, &Colours::default());
        assert_eq!(cells.len(), 2);
        assert_eq!(cells[0][2].ch, '*'); // a star on the sky is a character, not a pixel
        assert_eq!(cells[1][1].ch, '▄'); // an eye (k) over mint: only the lower pixel is drawn
    }
}
