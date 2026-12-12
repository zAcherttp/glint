//! glTF 2.0 geometry loader (`.glb`, or `.gltf` with an external or base64 buffer). Dependency-free.
//!
//! Every triangle primitive of the default scene is flattened into one `Geo`, with node transforms
//! (matrix or TRS) applied. Materials come along as PBR factors plus base-colour, metallic-roughness,
//! emissive and normal textures (PNG or baseline JPEG) with the UV set they name (`Geo::parts`, one part
//! index per triangle), used when the preset names no material. Tangents are derived per triangle from the
//! UVs (a `TANGENT` attribute is ignored). Occlusion maps, samplers (textures always repeat), sparse
//! accessors, skins and animation are ignored.

use crate::geo::{Geo, Part};
use crate::math::{v3, Mat4, V3};
use crate::scene::{Maps, Texture};
use std::path::Path;

// ---------- minimal JSON ----------

#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(kv) => kv.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    pub fn at(&self, i: usize) -> Option<&Json> {
        match self {
            Json::Arr(a) => a.get(i),
            _ => None,
        }
    }
    pub fn arr(&self) -> &[Json] {
        match self {
            Json::Arr(a) => a,
            _ => &[],
        }
    }
    pub fn num(&self) -> Option<f64> {
        match self {
            Json::Num(n) => Some(*n),
            _ => None,
        }
    }
    pub fn idx(&self) -> Option<usize> {
        self.num().filter(|n| *n >= 0.0).map(|n| n as usize)
    }
    pub fn str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }
    fn nums(&self) -> Vec<f32> {
        self.arr().iter().filter_map(Json::num).map(|n| n as f32).collect()
    }
}

pub fn parse_json(src: &str) -> Result<Json, String> {
    let b = src.as_bytes();
    let mut i = 0;
    let v = value(b, &mut i, 0)?;
    skip_ws(b, &mut i);
    if i != b.len() {
        return Err(format!("json: trailing data at byte {i}"));
    }
    Ok(v)
}

fn skip_ws(b: &[u8], i: &mut usize) {
    while *i < b.len() && b[*i].is_ascii_whitespace() {
        *i += 1;
    }
}

fn value(b: &[u8], i: &mut usize, depth: usize) -> Result<Json, String> {
    if depth > 128 {
        return Err("json: nested too deeply".into());
    }
    skip_ws(b, i);
    let err = |i: usize| format!("json: unexpected input at byte {i}");
    match b.get(*i) {
        Some(b'{') => {
            *i += 1;
            let mut kv = Vec::new();
            loop {
                skip_ws(b, i);
                if b.get(*i) == Some(&b'}') {
                    *i += 1;
                    return Ok(Json::Obj(kv));
                }
                let Json::Str(k) = value(b, i, depth + 1)? else { return Err(err(*i)) };
                skip_ws(b, i);
                if b.get(*i) != Some(&b':') {
                    return Err(err(*i));
                }
                *i += 1;
                kv.push((k, value(b, i, depth + 1)?));
                skip_ws(b, i);
                match b.get(*i) {
                    Some(b',') => *i += 1,
                    Some(b'}') => {}
                    _ => return Err(err(*i)),
                }
            }
        }
        Some(b'[') => {
            *i += 1;
            let mut a = Vec::new();
            loop {
                skip_ws(b, i);
                if b.get(*i) == Some(&b']') {
                    *i += 1;
                    return Ok(Json::Arr(a));
                }
                a.push(value(b, i, depth + 1)?);
                skip_ws(b, i);
                match b.get(*i) {
                    Some(b',') => *i += 1,
                    Some(b']') => {}
                    _ => return Err(err(*i)),
                }
            }
        }
        Some(b'"') => {
            *i += 1;
            let mut s = String::new();
            loop {
                let c = *b.get(*i).ok_or("json: unterminated string")?;
                *i += 1;
                match c {
                    b'"' => return Ok(Json::Str(s)),
                    b'\\' => {
                        let e = *b.get(*i).ok_or("json: bad escape")?;
                        *i += 1;
                        match e {
                            b'n' => s.push('\n'),
                            b't' => s.push('\t'),
                            b'r' => s.push('\r'),
                            b'b' => s.push('\u{8}'),
                            b'f' => s.push('\u{c}'),
                            b'u' => {
                                let hex = std::str::from_utf8(b.get(*i..*i + 4).ok_or("json: bad \\u")?)
                                    .map_err(|_| "json: bad \\u")?;
                                let cp = u32::from_str_radix(hex, 16).map_err(|_| "json: bad \\u")?;
                                *i += 4;
                                s.push(char::from_u32(cp).unwrap_or('\u{fffd}'));
                            }
                            other => s.push(other as char),
                        }
                    }
                    _ => {
                        // copy the whole UTF-8 sequence
                        let start = *i - 1;
                        let len = match c {
                            0..=0x7f => 1,
                            0xc0..=0xdf => 2,
                            0xe0..=0xef => 3,
                            _ => 4,
                        };
                        let end = (start + len).min(b.len());
                        s.push_str(std::str::from_utf8(&b[start..end]).unwrap_or("\u{fffd}"));
                        *i = end;
                    }
                }
            }
        }
        Some(b't') if b[*i..].starts_with(b"true") => {
            *i += 4;
            Ok(Json::Bool(true))
        }
        Some(b'f') if b[*i..].starts_with(b"false") => {
            *i += 5;
            Ok(Json::Bool(false))
        }
        Some(b'n') if b[*i..].starts_with(b"null") => {
            *i += 4;
            Ok(Json::Null)
        }
        Some(c) if *c == b'-' || c.is_ascii_digit() => {
            let start = *i;
            while *i < b.len() && matches!(b[*i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
                *i += 1;
            }
            let t = std::str::from_utf8(&b[start..*i]).map_err(|_| err(start))?;
            t.parse().map(Json::Num).map_err(|_| err(start))
        }
        _ => Err(err(*i)),
    }
}

// ---------- buffers ----------

fn base64(s: &str) -> Result<Vec<u8>, String> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        } as u32)
    };
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut n) = (0u32, 0);
    for &c in s.as_bytes() {
        if c == b'=' || c.is_ascii_whitespace() {
            continue;
        }
        acc = (acc << 6) | val(c).ok_or("gltf: bad base64")?;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((acc >> n) as u8);
        }
    }
    Ok(out)
}

fn u32le(b: &[u8], at: usize) -> Result<u32, String> {
    b.get(at..at + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]])).ok_or_else(|| "glb: truncated".into())
}

/// Split a `.glb` into its JSON text and binary chunk.
fn glb_chunks(bytes: &[u8]) -> Result<(String, Vec<u8>), String> {
    if bytes.get(0..4) != Some(b"glTF") {
        return Err("glb: bad magic".into());
    }
    if u32le(bytes, 4)? != 2 {
        return Err("glb: only glTF 2.0 is supported".into());
    }
    let total = (u32le(bytes, 8)? as usize).min(bytes.len());
    let (mut at, mut json, mut bin) = (12usize, None, Vec::new());
    while at + 8 <= total {
        let len = u32le(bytes, at)? as usize;
        let kind = u32le(bytes, at + 4)?;
        let data = bytes.get(at + 8..at + 8 + len).ok_or("glb: chunk past end of file")?;
        match kind {
            0x4E4F_534A => json = Some(String::from_utf8_lossy(data).into_owned()),
            0x004E_4942 => bin = data.to_vec(),
            _ => {}
        }
        at += 8 + len;
    }
    Ok((json.ok_or("glb: no JSON chunk")?, bin))
}

struct Doc {
    json: Json,
    buffers: Vec<Vec<u8>>,
}

impl Doc {
    /// Read accessor `a` as `width`-wide float tuples (normalized integers are mapped to 0..1).
    fn floats(&self, a: usize, width: usize) -> Result<Vec<f32>, String> {
        let acc = self.json.get("accessors").and_then(|x| x.at(a)).ok_or("gltf: bad accessor")?;
        let count = acc.get("count").and_then(Json::idx).unwrap_or(0);
        let ctype = acc.get("componentType").and_then(Json::idx).unwrap_or(5126);
        let comps = match acc.get("type").and_then(Json::str).unwrap_or("SCALAR") {
            "SCALAR" => 1,
            "VEC2" => 2,
            "VEC3" => 3,
            "VEC4" => 4,
            t => return Err(format!("gltf: unsupported accessor type {t}")),
        };
        let csize = match ctype {
            5120 | 5121 => 1,
            5122 | 5123 => 2,
            5125 | 5126 => 4,
            c => return Err(format!("gltf: unsupported component type {c}")),
        };
        let Some(bv_i) = acc.get("bufferView").and_then(Json::idx) else {
            if count > 1 << 24 {
                return Err("gltf: accessor too large".into());
            }
            return Ok(vec![0.0; count * width]); // sparse/zero accessor: all zeros
        };
        let bv = self.json.get("bufferViews").and_then(|x| x.at(bv_i)).ok_or("gltf: bad bufferView")?;
        let buf = bv.get("buffer").and_then(Json::idx).and_then(|b| self.buffers.get(b)).ok_or("gltf: bad buffer")?;
        let base = bv.get("byteOffset").and_then(Json::idx).unwrap_or(0)
            + acc.get("byteOffset").and_then(Json::idx).unwrap_or(0);
        // a stride below the element size is invalid glTF: read tightly packed instead
        let stride = bv.get("byteStride").and_then(Json::idx).unwrap_or(0).max(comps * csize);
        let norm = acc.get("normalized") == Some(&Json::Bool(true));
        // check the extent before allocating: `count` comes from the file
        let last =
            count.checked_sub(1).map(|n| n.checked_mul(stride).and_then(|x| x.checked_add(base + comps * csize)));
        if let Some(end) = last {
            if end.is_none_or(|e| e > buf.len()) {
                return Err("gltf: accessor past end of buffer".into());
            }
        }
        let mut out = Vec::with_capacity(count * width);
        for e in 0..count {
            for c in 0..width {
                if c >= comps {
                    out.push(0.0);
                    continue;
                }
                let at = base + e * stride + c * csize;
                let s = buf.get(at..at + csize).ok_or("gltf: accessor past end of buffer")?;
                let v = match ctype {
                    5126 => f32::from_le_bytes([s[0], s[1], s[2], s[3]]),
                    5125 => u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f32,
                    5123 => u16::from_le_bytes([s[0], s[1]]) as f32 / if norm { 65535.0 } else { 1.0 },
                    5122 => i16::from_le_bytes([s[0], s[1]]) as f32 / if norm { 32767.0 } else { 1.0 },
                    5121 => s[0] as f32 / if norm { 255.0 } else { 1.0 },
                    _ => s[0] as i8 as f32 / if norm { 127.0 } else { 1.0 },
                };
                out.push(v);
            }
        }
        Ok(out)
    }

    fn indices(&self, a: usize) -> Result<Vec<u32>, String> {
        Ok(self.floats(a, 1)?.into_iter().map(|f| f as u32).collect())
    }
}

fn node_matrix(n: &Json) -> Mat4 {
    if let Some(m) = n.get("matrix") {
        let v = m.nums();
        if v.len() == 16 {
            let mut r = Mat4::IDENTITY;
            r.m.copy_from_slice(&v);
            return r;
        }
    }
    let t = n.get("translation").map(Json::nums).filter(|v| v.len() == 3).unwrap_or(vec![0.0; 3]);
    let q = n.get("rotation").map(Json::nums).filter(|v| v.len() == 4).unwrap_or(vec![0.0, 0.0, 0.0, 1.0]);
    let s = n.get("scale").map(Json::nums).filter(|v| v.len() == 3).unwrap_or(vec![1.0; 3]);
    let (x, y, z, w) = (q[0], q[1], q[2], q[3]);
    // rotation columns from the unit quaternion
    let rot = Mat4 {
        m: [
            1.0 - 2.0 * (y * y + z * z),
            2.0 * (x * y + z * w),
            2.0 * (x * z - y * w),
            0.0,
            2.0 * (x * y - z * w),
            1.0 - 2.0 * (x * x + z * z),
            2.0 * (y * z + x * w),
            0.0,
            2.0 * (x * z + y * w),
            2.0 * (y * z - x * w),
            1.0 - 2.0 * (x * x + y * y),
            0.0,
            0.0,
            0.0,
            0.0,
            1.0,
        ],
    };
    Mat4::translate(v3(t[0], t[1], t[2])).mul(&rot).mul(&Mat4::scale(v3(s[0], s[1], s[2])))
}

fn add_mesh(doc: &Doc, mesh: &Json, m: &Mat4, g: &mut Geo, default_part: u16) -> Result<(), String> {
    for p in mesh.get("primitives").map(Json::arr).unwrap_or(&[]) {
        if p.get("mode").and_then(Json::idx).unwrap_or(4) != 4 {
            continue; // points, lines, strips: skip
        }
        let attrs = p.get("attributes").ok_or("gltf: primitive without attributes")?;
        let Some(pa) = attrs.get("POSITION").and_then(Json::idx) else { continue };
        let pos = doc.floats(pa, 3)?;
        let nrm = match attrs.get("NORMAL").and_then(Json::idx) {
            Some(na) => Some(doc.floats(na, 3)?),
            None => None,
        };
        let part = p.get("material").and_then(Json::idx).map_or(default_part, |i| i.min(default_part as usize) as u16);
        // the UV set the material's textures name (`texCoord`, default 0)
        let set = g.parts.get(part as usize).map_or(0, |p| p.uv_set);
        let uvs = match attrs.get(&format!("TEXCOORD_{set}")).and_then(Json::idx) {
            Some(ta) => Some(doc.floats(ta, 2)?),
            None => None,
        };
        // UVs are per vertex for the whole mesh: once any primitive has them, pad the others with zeros
        let with_uv = uvs.is_some() || !g.uv.is_empty();
        if with_uv {
            g.uv.resize(g.pos.len(), [0.0; 2]);
        }
        let nv = pos.len() / 3;
        let idx = match p.get("indices").and_then(Json::idx) {
            Some(ia) => doc.indices(ia)?,
            None => (0..nv as u32).collect(),
        };
        let at = |v: &[f32], i: usize| v3(v[i * 3], v[i * 3 + 1], v[i * 3 + 2]);
        for t in idx.chunks_exact(3) {
            let (a, b, c) = (t[0] as usize, t[1] as usize, t[2] as usize);
            if a >= nv || b >= nv || c >= nv {
                return Err("gltf: index out of range".into());
            }
            let (pa, pb, pc) = (m.point(at(&pos, a)), m.point(at(&pos, b)), m.point(at(&pos, c)));
            let flat = (pb - pa).cross(pc - pa).norm();
            let n = |i: usize| nrm.as_ref().filter(|v| v.len() >= i * 3 + 3).map_or(flat, |v| m.normal(at(v, i)));
            let i0 = g.push_vert(pa, n(a));
            g.push_vert(pb, n(b));
            g.push_vert(pc, n(c));
            if with_uv {
                for k in [a, b, c] {
                    g.uv.push(uvs.as_ref().and_then(|u| u.get(k * 2..k * 2 + 2)).map_or([0.0; 2], |u| [u[0], u[1]]));
                }
            }
            g.push_tri(i0, i0 + 1, i0 + 2);
            g.part.push(part);
        }
    }
    Ok(())
}

fn walk(doc: &Doc, node: usize, parent: &Mat4, g: &mut Geo, depth: usize, dp: u16) -> Result<(), String> {
    if depth > 64 {
        return Err("gltf: node hierarchy too deep (cycle?)".into());
    }
    let n = doc.json.get("nodes").and_then(|x| x.at(node)).ok_or("gltf: bad node index")?;
    let m = parent.mul(&node_matrix(n));
    if let Some(mi) = n.get("mesh").and_then(Json::idx) {
        let mesh = doc.json.get("meshes").and_then(|x| x.at(mi)).ok_or("gltf: bad mesh index")?;
        add_mesh(doc, mesh, &m, g, dp)?;
    }
    for c in n.get("children").map(Json::arr).unwrap_or(&[]) {
        if let Some(ci) = c.idx() {
            walk(doc, ci, &m, g, depth + 1, dp)?;
        }
    }
    Ok(())
}

/// Load the default scene of a `.glb` / `.gltf` file as one mesh.
pub fn load(path: &Path) -> Result<Geo, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let dir = path.parent().unwrap_or(Path::new("."));
    let (text, bin) = if bytes.starts_with(b"glTF") {
        glb_chunks(&bytes)?
    } else {
        (String::from_utf8_lossy(&bytes).into_owned(), Vec::new())
    };
    let json = parse_json(&text)?;
    let mut buffers = Vec::new();
    for (i, b) in json.get("buffers").map(Json::arr).unwrap_or(&[]).iter().enumerate() {
        buffers.push(match b.get("uri").and_then(Json::str) {
            None if i == 0 => bin.clone(),
            None => Vec::new(),
            Some(u) if u.starts_with("data:") => base64(u.split_once(',').map(|x| x.1).unwrap_or(""))?,
            Some(u) => std::fs::read(dir.join(uri_path(u))).map_err(|e| format!("gltf buffer {u}: {e}"))?,
        });
    }
    let doc = Doc { json, buffers };
    let mut g = Geo { parts: materials(&doc, dir), ..Geo::default() };
    let dp = g.parts.len() as u16; // primitives without a material
    let scene = doc.json.get("scene").and_then(Json::idx).unwrap_or(0);
    let roots: Vec<usize> = match doc.json.get("scenes").and_then(|s| s.at(scene)) {
        Some(s) => s.get("nodes").map(Json::arr).unwrap_or(&[]).iter().filter_map(Json::idx).collect(),
        None => Vec::new(),
    };
    if roots.is_empty() {
        // no scene graph: every mesh at the origin
        for mesh in doc.json.get("meshes").map(Json::arr).unwrap_or(&[]) {
            add_mesh(&doc, mesh, &Mat4::IDENTITY, &mut g, dp)?;
        }
    } else {
        for r in roots {
            walk(&doc, r, &Mat4::IDENTITY, &mut g, 0, dp)?;
        }
    }
    if g.tri.is_empty() {
        return Err(format!("{}: no triangles", path.display()));
    }
    if g.parts.is_empty() {
        g.part.clear(); // no materials in the file: the preset's material applies
    } else if g.part.contains(&dp) {
        g.parts.push(Part {
            name: "default".into(),
            base: V3::splat(0.6),
            metallic: 0.0,
            roughness: 0.6,
            emissive: V3::ZERO,
            uv_set: 0,
            maps: Maps::default(),
        });
    }
    Ok(g.finish())
}

/// glTF materials as PBR factors plus the base-colour, metallic-roughness and emissive textures (PNG or
/// baseline JPEG), and the normal map. Missing factors take the spec defaults; occlusion maps are ignored.
fn materials(doc: &Doc, dir: &Path) -> Vec<Part> {
    let json = &doc.json;
    let list = json.get("materials").map(Json::arr).unwrap_or(&[]);
    list.iter()
        .take(u16::MAX as usize - 1)
        .enumerate()
        .map(|(i, m)| {
            let pbr = m.get("pbrMetallicRoughness");
            let f = |k: &str, d: f32| pbr.and_then(|p| p.get(k)).and_then(Json::num).map_or(d, |x| x as f32);
            let c = pbr.and_then(|p| p.get("baseColorFactor")).map(Json::nums).unwrap_or_default();
            let e = m.get("emissiveFactor").map(Json::nums).unwrap_or_default();
            let strength = m
                .get("extensions")
                .and_then(|x| x.get("KHR_materials_emissive_strength"))
                .and_then(|x| x.get("emissiveStrength"))
                .and_then(Json::num)
                .unwrap_or(1.0) as f32;
            let v = |a: &[f32], d: f32| if a.len() >= 3 { v3(a[0], a[1], a[2]) } else { V3::splat(d) };
            Part {
                name: m.get("name").and_then(Json::str).map_or_else(|| format!("material{i}"), str::to_string),
                base: v(&c, 1.0),
                metallic: f("metallicFactor", 1.0).clamp(0.0, 1.0),
                roughness: f("roughnessFactor", 1.0).clamp(0.0, 1.0),
                emissive: v(&e, 0.0) * strength,
                uv_set: ["baseColorTexture", "metallicRoughnessTexture"]
                    .iter()
                    .find_map(|k| pbr?.get(k)?.get("texCoord")?.idx())
                    .or_else(|| m.get("emissiveTexture")?.get("texCoord")?.idx())
                    .or_else(|| m.get("normalTexture")?.get("texCoord")?.idx())
                    .unwrap_or(0)
                    .min(7) as u8,
                maps: Maps {
                    base: slot(pbr, "baseColorTexture").and_then(|ti| texture(doc, dir, ti, true)),
                    mr: slot(pbr, "metallicRoughnessTexture").and_then(|ti| texture(doc, dir, ti, false)),
                    emissive: slot(Some(m), "emissiveTexture").and_then(|ti| texture(doc, dir, ti, true)),
                    normal: slot(Some(m), "normalTexture").and_then(|ti| texture(doc, dir, ti, false)),
                    normal_scale: m.get("normalTexture").and_then(|t| t.get("scale")).and_then(Json::num).unwrap_or(1.0)
                        as f32,
                },
            }
        })
        .collect()
}

/// Decode glTF texture `ti` (image from a bufferView, a data: URI or a file next to the model): PNG or
/// baseline JPEG.
fn texture(doc: &Doc, dir: &Path, ti: usize, srgb: bool) -> Option<std::sync::Arc<Texture>> {
    let src = doc.json.get("textures")?.at(ti)?.get("source")?.idx()?;
    let img = doc.json.get("images")?.at(src)?;
    let bytes = if let Some(bv) = img.get("bufferView").and_then(Json::idx) {
        let v = doc.json.get("bufferViews")?.at(bv)?;
        let buf = doc.buffers.get(v.get("buffer")?.idx()?)?;
        let off = v.get("byteOffset").and_then(Json::idx).unwrap_or(0);
        buf.get(off..off.checked_add(v.get("byteLength")?.idx()?)?)?.to_vec()
    } else {
        match img.get("uri")?.str()? {
            u if u.starts_with("data:") => base64(u.split_once(',')?.1).ok()?,
            u => std::fs::read(dir.join(uri_path(u))).ok()?,
        }
    };
    Texture::decode_as(&bytes, srgb).ok().map(std::sync::Arc::new)
}

/// Texture index of a material slot such as `{"baseColorTexture": {"index": 0}}`.
fn slot(obj: Option<&Json>, key: &str) -> Option<usize> {
    obj?.get(key)?.get("index")?.idx()
}

/// A relative glTF URI as a file path: `%XX` escapes decoded (`my%20tex.png` -> `my tex.png`).
fn uri_path(u: &str) -> String {
    let b = u.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        match (b[i], b.get(i + 1).copied().and_then(hex), b.get(i + 2).copied().and_then(hex)) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (c, _, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_parses() {
        let j = parse_json(r#"{"a": [1, -2.5e1, true, null], "s": "x\"éy", "o": {}}"#).unwrap();
        assert_eq!(j.get("a").unwrap().at(1).unwrap().num(), Some(-25.0));
        assert_eq!(j.get("s").unwrap().str(), Some("x\"éy"));
        assert!(parse_json("[1,]x").is_err());
    }

    #[test]
    fn hostile_input_is_an_error_not_a_crash() {
        assert!(parse_json(&"[".repeat(100_000)).is_err());
        // a huge count must fail on the bounds check, before any allocation
        let doc = Doc {
            json: parse_json(
                r#"{"accessors":[{"bufferView":0,"componentType":5126,"count":4000000000000,"type":"VEC3"},
                               {"componentType":5126,"count":4000000000000,"type":"VEC3"}],
                   "bufferViews":[{"buffer":0,"byteLength":12}]}"#,
            )
            .unwrap(),
            buffers: vec![vec![0; 12]],
        };
        assert!(doc.floats(0, 3).is_err());
        assert!(doc.floats(1, 3).is_err());
    }

    #[test]
    fn base64_decodes() {
        assert_eq!(uri_path("my%20tex%2Fx.png"), "my tex/x.png");
        assert_eq!(uri_path("100%.png"), "100%.png");
        assert_eq!(base64("aGVsbG8=").unwrap(), b"hello");
    }

    /// Build a GLB by hand: one triangle with u16 indices, under a translated + scaled node.
    #[test]
    fn glb_triangle_with_node_transform() {
        let mut bin = Vec::new();
        for f in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
            bin.extend_from_slice(&f.to_le_bytes());
        }
        for i in [0u16, 1, 2] {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let json = format!(
            r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],
            "nodes":[{{"children":[1],"translation":[0,0,5]}},{{"mesh":0,"scale":[2,2,2]}}],
            "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}},"indices":1,"material":0}}]}}],
            "materials":[{{"name":"red","pbrMetallicRoughness":{{"baseColorFactor":[0.8,0.1,0.1,1],"roughnessFactor":0.3}},
                           "emissiveFactor":[1,0.5,0],"extensions":{{"KHR_materials_emissive_strength":{{"emissiveStrength":2}}}}}}],
            "accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"}},
                         {{"bufferView":1,"componentType":5123,"count":3,"type":"SCALAR"}}],
            "bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":36}},{{"buffer":0,"byteOffset":36,"byteLength":6}}],
            "buffers":[{{"byteLength":{}}}]}}"#,
            bin.len()
        );
        let mut jb = json.into_bytes();
        while jb.len() % 4 != 0 {
            jb.push(b' ');
        }
        let mut glb = Vec::new();
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&((12 + 8 + jb.len() + 8 + bin.len()) as u32).to_le_bytes());
        glb.extend_from_slice(&(jb.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
        glb.extend_from_slice(&jb);
        glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x004E_4942u32.to_le_bytes());
        glb.extend_from_slice(&bin);
        let path = std::env::temp_dir().join(format!("glint-test-{}.glb", std::process::id()));
        std::fs::write(&path, &glb).unwrap();
        let g = load(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(g.tri.len(), 1);
        assert!((g.pos[1] - v3(2.0, 0.0, 5.0)).len() < 1e-5, "{:?}", g.pos);
        assert!((g.pos[2] - v3(0.0, 2.0, 5.0)).len() < 1e-5);
        // flat normal of a CCW triangle in the XY plane points +Z
        assert!(g.nrm[0].z > 0.99);
        // material factors, spec defaults (metallic 1) and the emissive strength extension
        assert_eq!(g.part, vec![0]);
        assert_eq!(g.parts.len(), 1, "no default part when every primitive has a material");
        let p = &g.parts[0];
        assert_eq!(p.name, "red");
        assert!((p.base - v3(0.8, 0.1, 0.1)).len() < 1e-6 && p.metallic == 1.0 && (p.roughness - 0.3).abs() < 1e-6);
        assert!((p.emissive - v3(2.0, 1.0, 0.0)).len() < 1e-6);
    }
}
