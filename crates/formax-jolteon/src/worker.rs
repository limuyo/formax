use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use crate::compositor::SceneObjectBounds;
use crate::oracle::FrameMetrics;
use crate::JolteonError;

pub fn staging_dir() -> PathBuf {
    let candidate = Path::new("/dev/shm/formax");
    if Path::new("/dev/shm").is_dir() && fs::create_dir_all(candidate).is_ok() {
        let probe = candidate.join(format!(".probe_{}", std::process::id()));
        if fs::write(&probe, b"ok").is_ok() {
            let _ = fs::remove_file(&probe);
            return candidate.to_path_buf();
        }
    }
    let fallback = std::env::temp_dir().join("formax");
    let _ = fs::create_dir_all(&fallback);
    fallback
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CameraView {
    pub eye: [f32; 3],
    pub target: [f32; 3],
    pub up: [f32; 3],
    pub ortho_half_extent: Option<f32>,
    pub fov_deg: f32,
}

impl CameraView {
    pub fn orthographic(eye: [f32; 3], target: [f32; 3], up: [f32; 3], half_extent: f32) -> Self {
        Self {
            eye,
            target,
            up,
            ortho_half_extent: Some(half_extent.max(0.05)),
            fov_deg: 45.0,
        }
    }

    pub fn perspective(eye: [f32; 3], target: [f32; 3], up: [f32; 3], fov_deg: f32) -> Self {
        Self {
            eye,
            target,
            up,
            ortho_half_extent: None,
            fov_deg: fov_deg.clamp(10.0, 120.0),
        }
    }
}

#[derive(Debug, Clone)]
pub struct FrameBuffer {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub depth: Vec<f32>,
    pub sky_mask: Vec<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalRequest {
    pub scene_path: String,
    pub output_path: String,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub camera: Option<CameraView>,
    #[serde(default)]
    pub tier2_features: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalResponse {
    pub ok: bool,
    #[serde(default)]
    pub output_path: Option<String>,
    #[serde(default)]
    pub render_ms: u64,
    #[serde(default)]
    pub metrics: Option<FrameMetrics>,
    #[serde(default)]
    pub error: Option<String>,
}

pub trait EvalBackend {
    fn backend_name(&self) -> &'static str;
    fn eval_frame(&mut self, req: &EvalRequest) -> Result<EvalResponse, JolteonError>;
}

struct ChildHandle {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

pub struct ProcessEvalWorker {
    bin: PathBuf,
    args: Vec<String>,
    proc: Option<ChildHandle>,
}

impl ProcessEvalWorker {
    pub fn new(bin: impl Into<PathBuf>) -> Self {
        Self::with_args(bin, vec!["eval-worker".to_string()])
    }

    pub fn with_args(bin: impl Into<PathBuf>, args: Vec<String>) -> Self {
        Self {
            bin: bin.into(),
            args,
            proc: None,
        }
    }

    fn ensure_spawned(&mut self) -> Result<&mut ChildHandle, JolteonError> {
        if self.proc.is_none() {
            let mut child = Command::new(&self.bin)
                .args(&self.args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()?;
            let err = |m: &str| JolteonError::WorkerProtocol(m.into());
            let stdin = child.stdin.take().ok_or_else(|| err("no stdin"))?;
            let stdout = child.stdout.take().ok_or_else(|| err("no stdout"))?;
            self.proc = Some(ChildHandle {
                child,
                stdin,
                stdout: BufReader::new(stdout),
            });
        }
        self.proc
            .as_mut()
            .ok_or_else(|| JolteonError::WorkerProtocol("not spawned".into()))
    }

    fn terminate_current(&mut self) {
        if let Some(mut handle) = self.proc.take() {
            let _ = handle.child.kill();
            let _ = handle.child.wait();
        }
    }

    fn exchange_once(&mut self, payload: &[u8]) -> Result<EvalResponse, JolteonError> {
        let handle = self.ensure_spawned()?;
        handle.stdin.write_all(payload)?;
        handle.stdin.write_all(&[0u8])?;
        handle.stdin.flush()?;
        let mut buf = Vec::new();
        if handle.stdout.read_until(0u8, &mut buf)? == 0 {
            return Err(JolteonError::WorkerProtocol("worker EOF".into()));
        }
        if buf.last() == Some(&0u8) {
            buf.pop();
        }
        Ok(serde_json::from_slice(&buf)?)
    }
}

impl EvalBackend for ProcessEvalWorker {
    fn backend_name(&self) -> &'static str {
        "jolteon_process"
    }

    fn eval_frame(&mut self, req: &EvalRequest) -> Result<EvalResponse, JolteonError> {
        let payload = serde_json::to_vec(req)?;
        match self.exchange_once(&payload) {
            Ok(resp) => Ok(resp),
            Err(_) => {
                self.terminate_current();
                self.exchange_once(&payload)
            }
        }
    }
}

impl Drop for ProcessEvalWorker {
    fn drop(&mut self) {
        self.terminate_current();
    }
}

#[derive(Debug, Default, Clone)]
pub struct SoftwareEvalBackend {
    pub objects: Vec<SceneObjectBounds>,
}

impl SoftwareEvalBackend {
    pub fn new(objects: Vec<SceneObjectBounds>) -> Self {
        Self { objects }
    }

    pub fn render_view(
        objects: &[SceneObjectBounds],
        cam: &CameraView,
        width: u32,
        height: u32,
    ) -> FrameBuffer {
        let (w, h) = (width.max(1) as usize, height.max(1) as usize);
        let (wf, hf, count) = (w as f32, h as f32, w * h);
        let (mut rgba, mut depth, mut sky_mask) = (
            vec![0u8; count * 4],
            vec![f32::INFINITY; count],
            vec![true; count],
        );
        for (y, row) in rgba.chunks_exact_mut(w * 4).enumerate() {
            let t = (y as f32 / hf).clamp(0.0, 1.0);
            let (r, g, b) = (135. + 75. * t, 175. + 55. * t, 225. + 20. * t);
            row.as_chunks_mut::<4>()
                .0
                .fill([r as u8, g as u8, b as u8, 255]);
        }

        let fwd = normalize(sub3(cam.target, cam.eye));
        let mut right = cross3(fwd, cam.up);
        if dot3(right, right) < 1e-6 {
            let alt = if fwd[1].abs() < 0.9 {
                [0.0, 1.0, 0.0]
            } else {
                [1.0, 0.0, 0.0]
            };
            right = cross3(fwd, alt);
        }
        let right = normalize(right);
        let up = normalize(cross3(right, fwd));
        let (aspect, tan_half) = (wf / hf, (cam.fov_deg.to_radians() * 0.5).tan());
        let (light, ortho_inv) = (normalize([0.45, 0.65, 0.61]), inv_dir(fwd));
        let mut try_hit = |idx: usize, hit_t: f32, col: [u8; 3], n: [f32; 3]| {
            if hit_t > 0.001 && hit_t < depth[idx] {
                let s = 0.28 + 0.72 * dot3(n, light).max(0.0);
                let ch = |c: u8| (c as f32 * s).min(255.0) as u8;
                let px = [ch(col[0]), ch(col[1]), ch(col[2]), 255];
                rgba[idx * 4..idx * 4 + 4].copy_from_slice(&px);
                (depth[idx], sky_mask[idx]) = (hit_t, false);
            }
        };

        let basis = (right, up, fwd);
        let proj = (cam.ortho_half_extent, aspect, tan_half);
        for obj in objects {
            let Some([x0, x1, y0, y1]) = project_aabb(obj.aabb, cam.eye, basis, proj, (w, h))
            else {
                continue;
            };
            for y in y0..=y1 {
                let v = 1.0 - 2.0 * ((y as f32 + 0.5) / hf);
                if let Some(ext) = cam.ortho_half_extent {
                    let (rb, ue) = (add_s(cam.eye, up, v * ext), ext * aspect);
                    for x in x0..=x1 {
                        let o = add_s(rb, right, (2.0 * ((x as f32 + 0.5) / wf) - 1.0) * ue);
                        if let Some((t, n)) = ray_aabb(o, ortho_inv, obj.aabb) {
                            try_hit(y * w + x, t, obj.color, n);
                        }
                    }
                } else {
                    let (rb, ut) = (add_s(fwd, up, v * tan_half), aspect * tan_half);
                    for x in x0..=x1 {
                        let u = (2.0 * ((x as f32 + 0.5) / wf) - 1.0) * ut;
                        let inv = inv_dir(normalize(add_s(rb, right, u)));
                        if let Some((t, n)) = ray_aabb(cam.eye, inv, obj.aabb) {
                            try_hit(y * w + x, t, obj.color, n);
                        }
                    }
                }
            }
        }
        FrameBuffer {
            width: w as u32,
            height: h as u32,
            rgba,
            depth,
            sky_mask,
        }
    }
}

impl EvalBackend for SoftwareEvalBackend {
    fn backend_name(&self) -> &'static str {
        "jolteon_software"
    }

    fn eval_frame(&mut self, req: &EvalRequest) -> Result<EvalResponse, JolteonError> {
        let start = std::time::Instant::now();
        let cam = req.camera.clone().unwrap_or_else(|| {
            CameraView::perspective([3.0, -3.0, 2.5], [0.0, 0.0, 0.5], [0.0, 0.0, 1.0], 45.0)
        });
        let fb = Self::render_view(&self.objects, &cam, req.width, req.height);
        crate::compositor::encode_rgba_png(
            Path::new(&req.output_path),
            fb.width,
            fb.height,
            &fb.rgba,
        )?;
        Ok(EvalResponse {
            ok: true,
            output_path: Some(req.output_path.clone()),
            render_ms: start.elapsed().as_millis() as u64,
            metrics: Some(FrameMetrics::from_framebuffer(&fb, &self.objects)),
            error: None,
        })
    }
}

fn inv_dir(dir: [f32; 3]) -> [f32; 3] {
    dir.map(|c| {
        if c.abs() > 1e-8 {
            1.0 / c
        } else {
            f32::INFINITY
        }
    })
}

fn project_aabb(
    aabb: [[f32; 3]; 2],
    eye: [f32; 3],
    (r, up, fwd): ([f32; 3], [f32; 3], [f32; 3]),
    (ortho, asp, th): (Option<f32>, f32, f32),
    (w, h): (usize, usize),
) -> Option<[usize; 4]> {
    let (wf, hf, mw, mh) = (w as f32, h as f32, w - 1, h - 1);
    let (mut x0, mut y0, mut x1, mut y1) = (
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    );
    let (mut front, mut behind) = (false, false);
    for c in 0..8 {
        let d = sub3(
            [aabb[c & 1][0], aabb[(c >> 1) & 1][1], aabb[(c >> 2) & 1][2]],
            eye,
        );
        let rz = dot3(d, fwd);
        (front, behind) = (front || rz > 0.001, behind || rz <= 0.001);
        let (sx, sy) = match ortho {
            Some(ext) => (ext * asp, ext),
            None if rz > 0.001 => (rz * asp * th, rz * th),
            None => continue,
        };
        let px = (dot3(d, r) / sx + 1.0) * 0.5 * wf - 0.5;
        let py = (1.0 - dot3(d, up) / sy) * 0.5 * hf - 0.5;
        (x0, y0, x1, y1) = (x0.min(px), y0.min(py), x1.max(px), y1.max(py));
    }
    if !front {
        return None;
    }
    if ortho.is_none() && behind {
        return Some([0, mw, 0, mh]);
    }
    if x1 + 1.0 < 0.0 || x0 - 1.0 >= wf || y1 + 1.0 < 0.0 || y0 - 1.0 >= hf {
        return None;
    }
    let cl = |v: f32, hi: usize| v.clamp(0.0, hi as f32) as usize;
    let (ax, bx) = (cl((x0 - 1.0).floor(), mw), cl((x1 + 1.0).ceil(), mw));
    let (ay, by) = (cl((y0 - 1.0).floor(), mh), cl((y1 + 1.0).ceil(), mh));
    Some([ax, bx, ay, by])
}

fn ray_aabb(origin: [f32; 3], inv: [f32; 3], aabb: [[f32; 3]; 2]) -> Option<(f32, [f32; 3])> {
    let (mut tmin, mut tmax, mut axis_hit, mut sign_hit) =
        (f32::NEG_INFINITY, f32::INFINITY, 0, -1.0_f32);
    for a in 0..3 {
        if inv[a].is_infinite() {
            if origin[a] < aabb[0][a] || origin[a] > aabb[1][a] {
                return None;
            }
            continue;
        }
        let (a0, a1) = (aabb[0][a], aabb[1][a]);
        let (mut t0, mut t1, mut sign) =
            ((a0 - origin[a]) * inv[a], (a1 - origin[a]) * inv[a], -1.0);
        if t0 > t1 {
            std::mem::swap(&mut t0, &mut t1);
            sign = 1.0;
        }
        if t0 > tmin {
            (tmin, axis_hit, sign_hit) = (t0, a, sign);
        }
        tmax = tmax.min(t1);
        if tmax < tmin {
            return None;
        }
    }
    if tmax < 0.0 {
        return None;
    }
    let mut n = [0.0_f32; 3];
    n[axis_hit] = sign_hit;
    Some((tmin, n))
}

fn add_s(a: [f32; 3], b: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] + b[0] * s, a[1] + b[1] * s, a[2] + b[2] * s]
}
fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn normalize(v: [f32; 3]) -> [f32; 3] {
    let len = dot3(v, v).sqrt();
    if len < 1e-8 {
        [0.0, 0.0, 1.0]
    } else {
        v.map(|c| c / len)
    }
}
