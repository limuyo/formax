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
        let count = w * h;
        let (mut rgba, mut depth, mut sky_mask) = (
            vec![0u8; count * 4],
            vec![f32::INFINITY; count],
            vec![true; count],
        );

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
        let aspect = w as f32 / h as f32;
        let tan_half = (cam.fov_deg.to_radians() * 0.5).tan();
        let light = normalize([0.45, 0.65, 0.61]);

        for y in 0..h {
            let v = 1.0 - 2.0 * ((y as f32 + 0.5) / h as f32);
            let t = (y as f32 / h as f32).clamp(0.0, 1.0);
            let sky = [
                (135.0 + 75.0 * t) as u8,
                (175.0 + 55.0 * t) as u8,
                (225.0 + 20.0 * t) as u8,
            ];

            for x in 0..w {
                let u = 2.0 * ((x as f32 + 0.5) / w as f32) - 1.0;
                let (origin, dir) = match cam.ortho_half_extent {
                    Some(ext) => (lin3(cam.eye, right, u * ext * aspect, up, v * ext), fwd),
                    None => (
                        cam.eye,
                        normalize(lin3(fwd, right, u * aspect * tan_half, up, v * tan_half)),
                    ),
                };
                let inv = dir.map(|c| {
                    if c.abs() > 1e-8 {
                        1.0 / c
                    } else {
                        f32::INFINITY
                    }
                });
                let (mut best_t, mut best_col, mut best_n) = (f32::INFINITY, sky, [0.0, 0.0, 1.0]);
                for obj in objects {
                    if let Some((hit_t, n)) = ray_aabb(origin, inv, obj.aabb) {
                        if hit_t > 0.001 && hit_t < best_t {
                            (best_t, best_col, best_n) = (hit_t, obj.color, n);
                        }
                    }
                }
                let idx = y * w + x;
                let p = idx * 4;
                if best_t.is_finite() {
                    let s = 0.28 + 0.72 * dot3(best_n, light).max(0.0);
                    rgba[p..p + 4].copy_from_slice(&[
                        (best_col[0] as f32 * s).min(255.0) as u8,
                        (best_col[1] as f32 * s).min(255.0) as u8,
                        (best_col[2] as f32 * s).min(255.0) as u8,
                        255,
                    ]);
                    depth[idx] = best_t;
                    sky_mask[idx] = false;
                } else {
                    rgba[p..p + 4].copy_from_slice(&[sky[0], sky[1], sky[2], 255]);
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
        let (mut t0, mut t1, mut sign) = (
            (aabb[0][a] - origin[a]) * inv[a],
            (aabb[1][a] - origin[a]) * inv[a],
            -1.0_f32,
        );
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

fn lin3(base: [f32; 3], a: [f32; 3], sa: f32, b: [f32; 3], sb: f32) -> [f32; 3] {
    [
        base[0] + a[0] * sa + b[0] * sb,
        base[1] + a[1] * sa + b[1] * sb,
        base[2] + a[2] * sa + b[2] * sb,
    ]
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
