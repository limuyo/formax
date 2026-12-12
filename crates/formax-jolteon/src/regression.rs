use serde::{Deserialize, Serialize};

use crate::JolteonError;

pub const DEFAULT_PSNR_MIN_DB: f64 = 35.0;
pub const DEFAULT_SKY_MAE_U8_MAX: f64 = 2.0;
const MAX_PSNR_DB: f64 = 99.99;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnchorResult {
    pub psnr_db: f64,
    pub sky_mae_u8: f64,
    pub status: String,
}

pub fn compute_regression_metrics(
    ref_rgba: &[u8],
    cur_rgba: &[u8],
    sky_mask: &[bool],
    psnr_min_db: f64,
    sky_mae_u8_max: f64,
) -> Result<AnchorResult, JolteonError> {
    if ref_rgba.is_empty() || ref_rgba.len() != cur_rgba.len() || !ref_rgba.len().is_multiple_of(4)
    {
        return Err(JolteonError::InvalidInput(
            "RGBA buffers must be non-empty, equal length, and divisible by 4".into(),
        ));
    }
    let pixel_count = ref_rgba.len() / 4;
    if sky_mask.len() != pixel_count {
        return Err(JolteonError::InvalidInput(format!(
            "sky_mask length {} does not match pixel count {}",
            sky_mask.len(),
            pixel_count
        )));
    }

    let mut sq_err_sum = 0.0_f64;
    let mut sky_abs_sum = 0.0_f64;
    let mut sky_pixels = 0usize;

    for (i, &is_sky) in sky_mask.iter().enumerate() {
        let base = i * 4;
        for c in 0..3 {
            let diff = ref_rgba[base + c] as f64 - cur_rgba[base + c] as f64;
            sq_err_sum += diff * diff;
            if is_sky {
                sky_abs_sum += diff.abs();
            }
        }
        if is_sky {
            sky_pixels += 1;
        }
    }

    let mse = sq_err_sum / (pixel_count * 3) as f64;
    let psnr_db = if mse == 0.0 {
        MAX_PSNR_DB
    } else {
        (10.0 * (255.0_f64 * 255.0 / mse).log10()).min(MAX_PSNR_DB)
    };

    let sky_mae_u8 = if sky_pixels == 0 {
        0.0
    } else {
        sky_abs_sum / (sky_pixels * 3) as f64
    };

    let pass = psnr_db >= psnr_min_db && sky_mae_u8 <= sky_mae_u8_max;
    Ok(AnchorResult {
        psnr_db,
        sky_mae_u8,
        status: if pass { "pass".into() } else { "fail".into() },
    })
}
