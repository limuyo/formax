use serde::{Deserialize, Serialize};
use std::f32::consts::{PI, TAU};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrimError {
    EmptyPipe,
    ParseError(String),
    UnknownOp(String),
    InvalidArg(String),
    ScultaUnavailable,
}

impl std::fmt::Display for PrimError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for PrimError {}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MeshData {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
}

impl MeshData {
    pub fn aabb(&self) -> [[f32; 3]; 2] {
        if self.positions.is_empty() {
            return [[0.0; 3]; 2];
        }
        let mut b = [[f32::INFINITY; 3], [f32::NEG_INFINITY; 3]];
        for p in &self.positions {
            for i in 0..3 {
                (b[0][i], b[1][i]) = (b[0][i].min(p[i]), b[1][i].max(p[i]));
            }
        }
        b
    }

    pub fn to_glb_bytes(&self) -> Vec<u8> {
        let [mn, mx] = self.aabb();
        let (pc, nc, ic) = (self.positions.len(), self.normals.len(), self.indices.len());
        let (pl, nl, il) = (pc * 12, nc * 12, ic * 4);
        let mut bin = Vec::with_capacity(pl + nl + il + 4);
        let floats = self.positions.iter().chain(&self.normals).flatten();
        bin.extend(floats.flat_map(|c| c.to_le_bytes()));
        bin.extend(self.indices.iter().flat_map(|i| i.to_le_bytes()));
        bin.resize(bin.len().div_ceil(4) * 4, 0);
        let bl = bin.len();
        let mut jb = format!(
            r#"{{"asset":{{"version":"2.0","generator":"formax-prim"}},"scene":0,"scenes":[{{"nodes":[0]}}],"nodes":[{{"mesh":0}}],"meshes":[{{"primitives":[{{"attributes":{{"POSITION":0,"NORMAL":1}},"indices":2}}]}}],"accessors":[{{"bufferView":0,"componentType":5126,"count":{pc},"type":"VEC3","min":[{},{},{}],"max":[{},{},{}]}},{{"bufferView":1,"componentType":5126,"count":{nc},"type":"VEC3"}},{{"bufferView":2,"componentType":5125,"count":{ic},"type":"SCALAR"}}],"bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":{pl},"target":34962}},{{"buffer":0,"byteOffset":{pl},"byteLength":{nl},"target":34962}},{{"buffer":0,"byteOffset":{},"byteLength":{il},"target":34963}}],"buffers":[{{"byteLength":{bl}}}]}}"#,
            mn[0], mn[1], mn[2], mx[0], mx[1], mx[2], pl + nl
        ).into_bytes();
        jb.resize(jb.len().div_ceil(4) * 4, b' ');
        let tot = (28 + jb.len() + bl) as u32;
        let mut out = Vec::with_capacity(tot as usize);
        let h = [0x46546C67u32, 2, tot, jb.len() as u32, 0x4E4F534A];
        out.extend(h.into_iter().flat_map(u32::to_le_bytes));
        out.extend(&jb);
        out.extend((bl as u32).to_le_bytes());
        out.extend(0x004E4942u32.to_le_bytes());
        out.extend(&bin);
        out
    }
}

#[derive(Debug, Clone)]
pub struct ScultaAdapter {
    pub binary_path: PathBuf,
}

impl ScultaAdapter {
    pub fn eval_pipe_external(&self, pipe: &str) -> Result<Vec<u8>, PrimError> {
        let e = |_| PrimError::ScultaUnavailable;
        let mut cmd = Command::new(&self.binary_path);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut ch = cmd.spawn().map_err(e)?;
        let w = ch.stdin.take().map(|mut s| s.write_all(pipe.as_bytes()));
        let out = ch.wait_with_output().map_err(e)?;
        let ok = w.transpose().is_ok() && out.status.success() && !out.stdout.is_empty();
        ok.then_some(out.stdout).ok_or(PrimError::ScultaUnavailable)
    }
}

#[derive(Clone, Copy)]
enum Spec {
    Cyl(f32, f32, usize),
    Box(f32, f32, f32),
    Cone(f32, f32, usize),
}

type Res<T> = Result<T, PrimError>;

fn chk(ok: bool, op: &str) -> Res<()> {
    ok.then_some(())
        .ok_or_else(|| PrimError::InvalidArg(op.into()))
}

fn pos(vs: &[f32], op: &str) -> Res<()> {
    chk(vs.iter().all(|v| v.is_finite() && *v > 0.0), op)
}

fn norm(v: [f32; 3]) -> [f32; 3] {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if l > 1e-12 {
        v.map(|c| c / l)
    } else {
        [0.0, 0.0, 1.0]
    }
}

fn face(m: &mut MeshData, pts: &[[f32; 3]], n: [f32; 3], flip: bool) {
    let b = m.positions.len() as u32;
    m.positions.extend_from_slice(pts);
    m.normals.extend(std::iter::repeat_n(n, pts.len()));
    let (i1, i2) = if flip { (2, 1) } else { (1, 2) };
    m.indices.extend([b, b + i1, b + i2]);
    if pts.len() == 4 {
        m.indices.extend([b, b + i1 + 1, b + i2 + 1]);
    }
}

fn lathe(seg: usize, prof: &[(f32, f32)], sm: bool) -> MeshData {
    let (n, mut m) = (prof.len().saturating_sub(1) * seg, MeshData::default());
    m.positions.reserve(n * 2);
    m.normals.reserve(n * 2);
    m.indices.reserve(n * 6);
    let sc: Vec<_> = (0..seg)
        .map(|i| (TAU * i as f32 / seg as f32).sin_cos())
        .collect();
    for w in prof.windows(2) {
        let ((r0, z0), (r1, z1), b0) = (w[0], w[1], m.positions.len() as u32);
        let (nr, nz) = (z1 - z0, r0 - r1);
        for &(s, c) in &sc {
            let (p0, p1) = ([r0 * c, r0 * s, z0], [r1 * c, r1 * s, z1]);
            let ns = norm([nr * c, nr * s, nz]);
            m.positions.extend([p0, p1]);
            m.normals
                .extend(if sm { [norm(p0), norm(p1)] } else { [ns, ns] });
        }
        for i in 0..seg {
            let (a, b) = (b0 + 2 * i as u32, b0 + 2 * ((i + 1) % seg) as u32);
            for (r, t) in [(r0, [a, b, a + 1]), (r1, [b, b + 1, a + 1])] {
                if r > 0.0 {
                    m.indices.extend(t);
                }
            }
        }
    }
    m
}

fn box_mesh(hf: [f32; 3], bv: f32) -> MeshData {
    let b = bv.clamp(0.0, hf[0].min(hf[1]).min(hf[2]) * 0.45);
    let (ins, mut m) = ([hf[0] - b, hf[1] - b, hf[2] - b], MeshData::default());
    let pt = |ax: usize, a: f32, u: f32, v: f32| {
        let mut p = [0.0; 3];
        (p[ax], p[(ax + 1) % 3], p[(ax + 2) % 3]) = (a, u, v);
        p
    };
    let sg = |k: u8, bit: u8| if k & bit != 0 { 1.0_f32 } else { -1.0 };
    for ax in 0..3 {
        let (a1, a2) = ((ax + 1) % 3, (ax + 2) % 3);
        let (iu, iv, z) = (ins[a1], ins[a2], ins[ax]);
        for s in [-1.0_f32, 1.0] {
            let q =
                [(-iu, -iv), (iu, -iv), (iu, iv), (-iu, iv)].map(|t| pt(ax, s * hf[ax], t.0, t.1));
            face(&mut m, &q, pt(ax, s, 0.0, 0.0), s < 0.0);
        }
        if b > 1e-6 {
            for k in 0..4u8 {
                let (su, sv) = (sg(k, 1), sg(k, 2));
                let (u0, v0, u1, v1) = (su * hf[a1], sv * ins[a2], su * ins[a1], sv * hf[a2]);
                let q = [(-z, u0, v0), (-z, u1, v1), (z, u1, v1), (z, u0, v0)]
                    .map(|t| pt(ax, t.0, t.1, t.2));
                face(&mut m, &q, norm(pt(ax, 0.0, su, sv)), su * sv < 0.0);
            }
        }
    }
    if b > 1e-6 {
        for k in 0..8u8 {
            let s = [sg(k, 1), sg(k, 2), sg(k, 4)];
            let c = [0, 1, 2].map(|a| {
                let mut p = [s[0] * ins[0], s[1] * ins[1], s[2] * ins[2]];
                p[a] = s[a] * hf[a];
                p
            });
            face(&mut m, &c, norm(s), s[0] * s[1] * s[2] < 0.0);
        }
    }
    m
}

fn build_spec(spec: Spec, bv: f32) -> MeshData {
    match spec {
        Spec::Cyl(r, h, seg) | Spec::Cone(r, h, seg) => {
            let (z, b) = (h * 0.5, bv.clamp(0.0, r.min(h * 0.5) * 0.45));
            let (rb, zb) = (r - b, z - b);
            let p: &[(f32, f32)] = match (matches!(spec, Spec::Cyl(..)), b > 1e-6) {
                (true, true) => &[(0., -z), (rb, -z), (r, -zb), (r, zb), (rb, z), (0., z)],
                (true, false) => &[(0., -z), (r, -z), (r, z), (0., z)],
                (false, true) => &[(0., -z), (rb, -z), (r, -zb), (0., z)],
                (false, false) => &[(0., -z), (r, -z), (0., z)],
            };
            lathe(seg, p, false)
        }
        Spec::Box(w, d, h) => box_mesh([w * 0.5, d * 0.5, h * 0.5], bv),
    }
}

fn arg<T: std::str::FromStr>(kv: &[(&str, &str)], pa: &[&str], k: &str, i: usize, d: T) -> Res<T> {
    let v = kv
        .iter()
        .find(|x| x.0 == k)
        .map(|x| x.1)
        .or_else(|| pa.get(i).copied());
    v.map_or(Ok(d), |s| {
        s.parse().map_err(|_| PrimError::InvalidArg(s.into()))
    })
}

pub fn eval_pipe(pipe: &str) -> Result<MeshData, PrimError> {
    let (mut mesh, mut spec): (Option<MeshData>, Option<Spec>) = (None, None);
    for st in pipe.split('|').map(str::trim).filter(|s| !s.is_empty()) {
        let (name, arg_s) = match st.find('(') {
            Some(i) if st.ends_with(')') => (st[..i].trim(), &st[i + 1..st.len() - 1]),
            Some(_) => return Err(PrimError::ParseError(st.into())),
            None if st.contains(')') => return Err(PrimError::ParseError(st.into())),
            None => (st, ""),
        };
        let (mut kv, mut pa) = (vec![], vec![]);
        for p in arg_s.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            match p.split_once('=') {
                Some((k, v)) => kv.push((k.trim(), v.trim())),
                None => pa.push(p),
            }
        }
        let f =
            |k, i, d| arg::<f32>(&kv, &pa, k, i, d).and_then(|v| chk(v.is_finite(), k).map(|_| v));
        let u = |k, i, d| arg::<usize>(&kv, &pa, k, i, d);
        let prev = spec.take();
        match name {
            "cyl" | "cone" => {
                let (r, h, s) = (f("r", 0, 0.5)?, f("h", 1, 1.0)?, u("seg", 2, 32)?);
                pos(&[r, h], "cyl/cone")?;
                chk(s >= 3, "seg>=3")?;
                let sp = (if name == "cyl" { Spec::Cyl } else { Spec::Cone })(r, h, s);
                (mesh, spec) = (None, Some(sp));
            }
            "box" | "cube" => {
                let [w, d, h] = if name == "cube" {
                    [f("s", 0, 1.0)?; 3]
                } else {
                    [f("w", 0, 1.0)?, f("d", 1, 1.0)?, f("h", 2, 1.0)?]
                };
                pos(&[w, d, h], "box")?;
                (mesh, spec) = (None, Some(Spec::Box(w, d, h)));
            }
            "sphere" => {
                let (r, seg) = (f("r", 0, 0.5)?, u("seg", 1, 24)?);
                pos(&[r], "sphere")?;
                chk(seg >= 4, "seg>=4")?;
                let rn = (seg / 2).max(4);
                let pt = |i| {
                    let (s, c) = (PI * i as f32 / rn as f32).sin_cos();
                    (if i == 0 || i == rn { 0.0 } else { r * s }, -r * c)
                };
                mesh = Some(lathe(seg, &(0..=rn).map(pt).collect::<Vec<_>>(), true));
            }
            "plane" => {
                let (w, d) = (f("w", 0, 1.0)?, f("d", 1, 1.0)?);
                pos(&[w, d], "plane")?;
                let (x, y, mut m) = (w * 0.5, d * 0.5, MeshData::default());
                let q = [[-x, -y, 0.0], [x, -y, 0.0], [x, y, 0.0], [-x, y, 0.0]];
                face(&mut m, &q, [0.0, 0.0, 1.0], false);
                mesh = Some(m);
            }
            "bevel" => {
                chk(prev.is_some() || mesh.is_some(), "no mesh")?;
                let (mut ang, mut amt) = (30.0_f32, None);
                for &p in &pa {
                    let s = p.strip_prefix("sharp:");
                    let n = s
                        .unwrap_or(p)
                        .parse()
                        .map_err(|_| PrimError::InvalidArg(p.into()))?;
                    match s {
                        Some(_) => ang = n,
                        None => amt = Some(n),
                    }
                }
                let amt = amt.map_or_else(|| f("amount", 99, 0.02), Ok)?;
                chk(
                    ang.is_finite() && ang >= 0.0 && amt.is_finite() && amt >= 0.0,
                    "bevel",
                )?;
                if let Some(sp) = prev {
                    mesh = Some(build_spec(
                        sp,
                        if amt > 0.0 && ang <= 90.0 { amt } else { 0.0 },
                    ));
                }
            }
            "translate" | "scale" | "rotate" => {
                mesh = prev.map(|sp| build_spec(sp, 0.0)).or(mesh);
                let m = mesh
                    .as_mut()
                    .ok_or_else(|| PrimError::InvalidArg("no mesh".into()))?;
                match name {
                    "translate" => {
                        let (x, y, z) = (f("x", 0, 0.0)?, f("y", 1, 0.0)?, f("z", 2, 0.0)?);
                        m.positions
                            .iter_mut()
                            .for_each(|p| *p = [p[0] + x, p[1] + y, p[2] + z]);
                    }
                    "scale" => {
                        let uni = (pa.len() == 1 && kv.is_empty()) || kv.iter().any(|x| x.0 == "s");
                        let [x, y, z] = if uni {
                            [f("s", 0, 1.0)?; 3]
                        } else {
                            [f("x", 0, 1.0)?, f("y", 1, 1.0)?, f("z", 2, 1.0)?]
                        };
                        chk(x != 0.0 && y != 0.0 && z != 0.0, "scale")?;
                        for (p, n) in m.positions.iter_mut().zip(&mut m.normals) {
                            (*p, *n) = (
                                [p[0] * x, p[1] * y, p[2] * z],
                                norm([n[0] / x, n[1] / y, n[2] / z]),
                            );
                        }
                        if (x < 0.0) ^ (y < 0.0) ^ (z < 0.0) {
                            m.indices
                                .as_chunks_mut::<3>()
                                .0
                                .iter_mut()
                                .for_each(|t| t.swap(1, 2));
                        }
                    }
                    _ => {
                        let (sx, cx) = f("rx", 0, 0.0)?.to_radians().sin_cos();
                        let (sy, cy) = f("ry", 1, 0.0)?.to_radians().sin_cos();
                        let (sz, cz) = f("rz", 2, 0.0)?.to_radians().sin_cos();
                        let rot = |[x, y, z]: [f32; 3]| {
                            let (y1, z1) = (cx * y - sx * z, sx * y + cx * z);
                            let (x2, z2) = (cy * x + sy * z1, -sy * x + cy * z1);
                            [cz * x2 - sz * y1, sz * x2 + cz * y1, z2]
                        };
                        m.positions
                            .iter_mut()
                            .zip(&mut m.normals)
                            .for_each(|(p, n)| (*p, *n) = (rot(*p), norm(rot(*n))));
                    }
                }
            }
            _ => return Err(PrimError::UnknownOp(name.into())),
        }
    }
    spec.map(|sp| build_spec(sp, 0.0))
        .or(mesh)
        .ok_or(PrimError::EmptyPipe)
}
