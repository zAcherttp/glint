//! Parser for the `.glint` preset format (INI subset). See docs/PRESET_FORMAT.md.

use crate::math::{srgb_to_linear, v3, V3};

#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Num(f32),
    Vec(Vec<f32>),
    Color(V3),
    Str(String),
    Bool(bool),
    Ident(String),
    Call(String, Vec<Val>),
    List(Vec<Vec<f32>>),
}

impl Val {
    pub fn num(&self) -> Option<f32> {
        match self {
            Val::Num(n) => Some(*n),
            Val::Vec(v) if v.len() == 1 => Some(v[0]),
            _ => None,
        }
    }
    pub fn vec3(&self) -> Option<V3> {
        match self {
            Val::Num(n) => Some(V3::splat(*n)),
            Val::Vec(v) if v.len() >= 3 => Some(v3(v[0], v[1], v[2])),
            Val::Color(c) => Some(*c),
            _ => None,
        }
    }
    pub fn vec2(&self) -> Option<(f32, f32)> {
        match self {
            Val::Num(n) => Some((*n, *n)),
            Val::Vec(v) if v.len() >= 2 => Some((v[0], v[1])),
            _ => None,
        }
    }
    /// Colours: `#rrggbb` (sRGB, decoded to linear) or a linear triple / grey number.
    pub fn color(&self) -> Option<V3> {
        match self {
            Val::Color(c) => Some(*c),
            other => other.vec3(),
        }
    }
    pub fn word(&self) -> Option<&str> {
        match self {
            Val::Ident(s) | Val::Str(s) => Some(s),
            Val::Bool(true) => Some("on"),
            Val::Bool(false) => Some("off"),
            _ => None,
        }
    }
    pub fn boolean(&self) -> Option<bool> {
        match self {
            Val::Bool(b) => Some(*b),
            Val::Num(n) => Some(*n != 0.0),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Pair {
    pub key: String,
    pub val: Val,
    pub line: usize,
}

#[derive(Clone, Debug)]
pub struct Section {
    pub kind: String,
    pub name: String,
    pub line: usize,
    pub pairs: Vec<Pair>,
}

impl Section {
    pub fn get(&self, key: &str) -> Option<&Val> {
        self.pairs.iter().rev().find(|p| p.key == key).map(|p| &p.val)
    }
    pub fn f(&self, key: &str, d: f32) -> f32 {
        self.get(key).and_then(Val::num).unwrap_or(d)
    }
    pub fn v(&self, key: &str, d: V3) -> V3 {
        self.get(key).and_then(Val::vec3).unwrap_or(d)
    }
    pub fn c(&self, key: &str, d: V3) -> V3 {
        self.get(key).and_then(Val::color).unwrap_or(d)
    }
    pub fn w<'a>(&'a self, key: &str, d: &'a str) -> &'a str {
        self.get(key).and_then(Val::word).unwrap_or(d)
    }
    pub fn b(&self, key: &str, d: bool) -> bool {
        self.get(key).and_then(Val::boolean).unwrap_or(d)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Doc {
    pub sections: Vec<Section>,
}

impl Doc {
    pub fn first(&self, kind: &str) -> Option<&Section> {
        self.sections.iter().find(|s| s.kind == kind)
    }
}

fn strip_comment(line: &str) -> &str {
    if line.trim_start().starts_with('#') {
        return "";
    }
    let b = line.as_bytes();
    let mut in_str = false;
    for i in 0..b.len() {
        match b[i] {
            b'"' => in_str = !in_str,
            b'#' if !in_str => {
                let prev_ws = i == 0 || b[i - 1].is_ascii_whitespace();
                let next_ws = i + 1 >= b.len() || b[i + 1].is_ascii_whitespace();
                if prev_ws && next_ws {
                    return &line[..i];
                }
            }
            _ => {}
        }
    }
    line
}

pub fn parse(src: &str) -> Result<Doc, String> {
    let mut doc = Doc::default();
    for (n, raw) in src.lines().enumerate() {
        let line_no = n + 1;
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            let inner = line
                .strip_prefix('[')
                .and_then(|l| l.strip_suffix(']'))
                .ok_or_else(|| format!("line {line_no}: bad section header `{line}`"))?
                .trim();
            let mut it = inner.splitn(2, char::is_whitespace);
            let kind = it.next().unwrap_or("").trim().to_string();
            let name = it.next().unwrap_or("").trim().to_string();
            if kind.is_empty() {
                return Err(format!("line {line_no}: empty section header"));
            }
            doc.sections.push(Section { kind, name, line: line_no, pairs: Vec::new() });
            continue;
        }
        let (k, v) =
            line.split_once('=').ok_or_else(|| format!("line {line_no}: expected `key = value`, got `{line}`"))?;
        let sec = doc.sections.last_mut().ok_or_else(|| format!("line {line_no}: key outside any [section]"))?;
        let val = parse_val(v).map_err(|e| format!("line {line_no}: {e}"))?;
        sec.pairs.push(Pair { key: k.trim().to_string(), val, line: line_no });
    }
    Ok(doc)
}

fn split_top(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    let mut in_str = false;
    for (i, c) in s.char_indices() {
        match c {
            '"' => in_str = !in_str,
            '(' | '[' if !in_str => depth += 1,
            ')' | ']' if !in_str => depth -= 1,
            ',' if depth == 0 && !in_str => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

fn hex_color(tok: &str) -> Result<V3, String> {
    let h = tok.trim_start_matches('#');
    let h = if h.len() == 3 { h.chars().flat_map(|c| [c, c]).collect::<String>() } else { h.to_string() };
    if h.len() != 6 {
        return Err(format!("bad colour `{tok}`"));
    }
    let p = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).map_err(|_| format!("bad colour `{tok}`"));
    let (r, g, b) = (p(0)?, p(2)?, p(4)?);
    Ok(v3(srgb_to_linear(r as f32 / 255.0), srgb_to_linear(g as f32 / 255.0), srgb_to_linear(b as f32 / 255.0)))
}

fn is_ident(s: &str) -> bool {
    !s.is_empty()
        && s.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')
}

pub fn parse_val(s: &str) -> Result<Val, String> {
    let s = s.trim();
    if s.is_empty() {
        return Err("missing value".into());
    }
    if let Some(rest) = s.strip_prefix('"') {
        let inner = rest.strip_suffix('"').ok_or("unterminated string")?;
        return Ok(Val::Str(inner.to_string()));
    }
    if s == "on" {
        return Ok(Val::Bool(true));
    }
    if s == "off" {
        return Ok(Val::Bool(false));
    }
    if s.starts_with('[') {
        let inner = s.strip_prefix('[').and_then(|x| x.strip_suffix(']')).ok_or("unterminated list")?;
        let mut pts = Vec::new();
        for item in inner.split(',') {
            let nums: Result<Vec<f32>, _> = item.split_whitespace().map(str::parse::<f32>).collect();
            let nums = nums.map_err(|_| format!("bad number in list `{item}`"))?;
            if !nums.is_empty() {
                pts.push(nums);
            }
        }
        return Ok(Val::List(pts));
    }
    if s.starts_with('#') {
        let (tok, mul) = match s.split_once('*') {
            Some((a, b)) => (a.trim(), b.trim().parse::<f32>().map_err(|_| format!("bad multiplier `{b}`"))?),
            None => (s, 1.0),
        };
        return Ok(Val::Color(hex_color(tok)? * mul));
    }
    if let Some(p) = s.find('(') {
        let name = s[..p].trim();
        if is_ident(name) && s.ends_with(')') {
            let inner = &s[p + 1..s.len() - 1];
            let args = if inner.trim().is_empty() {
                Vec::new()
            } else {
                split_top(inner).into_iter().map(parse_val).collect::<Result<Vec<_>, _>>()?
            };
            return Ok(Val::Call(name.to_string(), args));
        }
    }
    let toks: Vec<&str> = s.split_whitespace().collect();
    let nums: Result<Vec<f32>, _> = toks.iter().map(|t| t.parse::<f32>()).collect();
    if let Ok(n) = nums {
        return Ok(if n.len() == 1 { Val::Num(n[0]) } else { Val::Vec(n) });
    }
    if toks.len() == 1 && is_ident(s) {
        return Ok(Val::Ident(s.to_string()));
    }
    Err(format!("cannot parse value `{s}`"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_values() {
        assert_eq!(parse_val("1.5").unwrap(), Val::Num(1.5));
        assert_eq!(parse_val("0 1 2").unwrap(), Val::Vec(vec![0.0, 1.0, 2.0]));
        assert_eq!(parse_val("on").unwrap(), Val::Bool(true));
        assert_eq!(parse_val("halftone").unwrap(), Val::Ident("halftone".into()));
        assert!(matches!(parse_val("#ffffff * 3").unwrap(), Val::Color(c) if (c.x - 3.0).abs() < 1e-4));
        match parse_val("sweep([0 1, 2 3], arc(0.7, 0.02), 0)").unwrap() {
            Val::Call(n, a) => {
                assert_eq!(n, "sweep");
                assert_eq!(a.len(), 3);
                assert_eq!(a[0], Val::List(vec![vec![0.0, 1.0], vec![2.0, 3.0]]));
                assert!(matches!(&a[1], Val::Call(n, _) if n == "arc"));
            }
            v => panic!("{v:?}"),
        }
    }

    #[test]
    fn comments_vs_colours() {
        let d = parse("# top\n[a b]\nx = #ff0000 # red\ny = 2 # two\n").unwrap();
        let s = &d.sections[0];
        assert_eq!(s.kind, "a");
        assert_eq!(s.name, "b");
        assert!(matches!(s.get("x"), Some(Val::Color(_))));
        assert_eq!(s.f("y", 0.0), 2.0);
    }
}
