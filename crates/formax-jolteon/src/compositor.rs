use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::oracle::FrameMetrics;
use crate::worker::{CameraView, FrameBuffer, SoftwareEvalBackend};
use crate::JolteonError;

const TILE_SIZE: u32 = 512;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SceneObjectBounds {
    pub handle: String,
    pub aabb: [[f32; 3]; 2],
    pub color: [u8; 3],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderArtifact {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub render_ms: u64,
    pub metrics: FrameMetrics,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeroCropsArtifact {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub handles: Vec<String>,
    pub hero_crops_ms: u64,
}

pub fn encode_rgba_png(
    path: &Path,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Result<(), JolteonError> {
    if rgba.len() != (width as usize) * (height as usize) * 4 {
        return Err(JolteonError::InvalidInput(
            "RGBA buffer size mismatch".into(),
        ));
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let mut encoder = png::Encoder::new(BufWriter::new(File::create(path)?), width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header()?.write_image_data(rgba)?;
    Ok(())
}

fn aabb_center_radius(min: [f32; 3], max: [f32; 3], min_r: f32) -> ([f32; 3], f32) {
    let c = [
        (min[0] + max[0]) * 0.5,
        (min[1] + max[1]) * 0.5,
        (min[2] + max[2]) * 0.5,
    ];
    let (dx, dy, dz) = (max[0] - min[0], max[1] - min[1], max[2] - min[2]);
    let r = (dx * dx + dy * dy + dz * dz).sqrt().max(min_r) * 0.5;
    (c, r)
}

fn scene_bounds(objects: &[SceneObjectBounds]) -> ([f32; 3], f32) {
    if objects.is_empty() {
        return ([0.0, 0.0, 0.0], 1.0);
    }
    let (mut min, mut max) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
    for obj in objects {
        for axis in 0..3 {
            min[axis] = min[axis].min(obj.aabb[0][axis]);
            max[axis] = max[axis].max(obj.aabb[1][axis]);
        }
    }
    aabb_center_radius(min, max, 0.2)
}

fn blit_tile(canvas: &mut [u8], canvas_w: u32, tile: &FrameBuffer, dst_x: u32, dst_y: u32) {
    let (cw, tw, th) = (canvas_w as usize, tile.width as usize, tile.height as usize);
    for y in 0..th {
        let src_off = y * tw * 4;
        let dst_off = ((dst_y as usize + y) * cw + dst_x as usize) * 4;
        canvas[dst_off..dst_off + tw * 4].copy_from_slice(&tile.rgba[src_off..src_off + tw * 4]);
    }
}

pub fn render_contact_6up(
    objects: &[SceneObjectBounds],
    out_path: &Path,
) -> Result<RenderArtifact, JolteonError> {
    let start = Instant::now();
    let (c, r) = scene_bounds(objects);
    let (dist, half_ext) = (r * 3.0, r * 1.35);
    let views = [
        CameraView::orthographic([c[0], c[1] - dist, c[2]], c, [0.0, 0.0, 1.0], half_ext),
        CameraView::orthographic([c[0], c[1] + dist, c[2]], c, [0.0, 0.0, 1.0], half_ext),
        CameraView::orthographic([c[0] - dist, c[1], c[2]], c, [0.0, 0.0, 1.0], half_ext),
        CameraView::orthographic([c[0] + dist, c[1], c[2]], c, [0.0, 0.0, 1.0], half_ext),
        CameraView::orthographic([c[0], c[1], c[2] + dist], c, [0.0, 1.0, 0.0], half_ext),
        CameraView::orthographic(
            [c[0] + dist * 0.65, c[1] - dist * 0.65, c[2] + dist * 0.55],
            c,
            [0.0, 0.0, 1.0],
            half_ext,
        ),
    ];

    let (canvas_w, canvas_h) = (TILE_SIZE * 3, TILE_SIZE * 2);
    let mut canvas = vec![0u8; (canvas_w * canvas_h * 4) as usize];
    let mut iso_metrics = FrameMetrics::passing();

    for (idx, cam) in views.iter().enumerate() {
        let tile = SoftwareEvalBackend::render_view(objects, cam, TILE_SIZE, TILE_SIZE);
        if idx == 5 {
            iso_metrics = FrameMetrics::from_framebuffer(&tile, objects);
        }
        blit_tile(
            &mut canvas,
            canvas_w,
            &tile,
            (idx as u32 % 3) * TILE_SIZE,
            (idx as u32 / 3) * TILE_SIZE,
        );
    }

    encode_rgba_png(out_path, canvas_w, canvas_h, &canvas)?;
    Ok(RenderArtifact {
        path: out_path.to_path_buf(),
        width: canvas_w,
        height: canvas_h,
        render_ms: start.elapsed().as_millis() as u64,
        metrics: iso_metrics,
    })
}

pub fn render_hero_crops(
    objects: &[SceneObjectBounds],
    focus_handles: &[String],
    out_path: &Path,
) -> Result<Option<HeroCropsArtifact>, JolteonError> {
    if focus_handles.is_empty() {
        return Ok(None);
    }
    let start = Instant::now();
    let selected: Vec<&SceneObjectBounds> = focus_handles
        .iter()
        .take(4)
        .map(|h| {
            objects
                .iter()
                .find(|o| o.handle == *h)
                .ok_or_else(|| JolteonError::UnknownHandle(h.clone()))
        })
        .collect::<Result<Vec<_>, _>>()?;

    let (cols, rows) = match selected.len() {
        1 => (1, 1),
        2 => (2, 1),
        _ => (2, 2),
    };
    let (canvas_w, canvas_h) = (cols * TILE_SIZE, rows * TILE_SIZE);
    let mut canvas = vec![24u8; (canvas_w * canvas_h * 4) as usize];
    for px in canvas.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }

    for (idx, obj) in selected.iter().enumerate() {
        let (c, r) = aabb_center_radius(obj.aabb[0], obj.aabb[1], 0.1);
        let dist = r * 2.6;
        let cam = CameraView::orthographic(
            [c[0] + dist * 0.65, c[1] - dist * 0.65, c[2] + dist * 0.45],
            c,
            [0.0, 0.0, 1.0],
            r * 1.15,
        );
        let tile = SoftwareEvalBackend::render_view(objects, &cam, TILE_SIZE, TILE_SIZE);
        blit_tile(
            &mut canvas,
            canvas_w,
            &tile,
            (idx as u32 % cols) * TILE_SIZE,
            (idx as u32 / cols) * TILE_SIZE,
        );
    }

    encode_rgba_png(out_path, canvas_w, canvas_h, &canvas)?;
    Ok(Some(HeroCropsArtifact {
        path: out_path.to_path_buf(),
        width: canvas_w,
        height: canvas_h,
        handles: selected.iter().map(|o| o.handle.clone()).collect(),
        hero_crops_ms: start.elapsed().as_millis() as u64,
    }))
}

pub fn render_single(
    objects: &[SceneObjectBounds],
    width: u32,
    height: u32,
    out_path: &Path,
) -> Result<RenderArtifact, JolteonError> {
    if width == 0 || height == 0 {
        return Err(JolteonError::InvalidInput(
            "width and height must be > 0".into(),
        ));
    }
    let start = Instant::now();
    let (c, r) = scene_bounds(objects);
    let dist = r * 3.1;
    let cam = CameraView::perspective(
        [c[0] + dist * 0.65, c[1] - dist * 0.65, c[2] + dist * 0.50],
        c,
        [0.0, 0.0, 1.0],
        45.0,
    );
    let fb = SoftwareEvalBackend::render_view(objects, &cam, width, height);
    let metrics = FrameMetrics::from_framebuffer(&fb, objects);
    encode_rgba_png(out_path, fb.width, fb.height, &fb.rgba)?;
    Ok(RenderArtifact {
        path: out_path.to_path_buf(),
        width: fb.width,
        height: fb.height,
        render_ms: start.elapsed().as_millis() as u64,
        metrics,
    })
}
