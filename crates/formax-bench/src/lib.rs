pub mod profile;
pub mod regression;

use serde::{Deserialize, Serialize};

pub use profile::{compute_latency_stats, run_profile_suite, LatencyStats, ProfileReport};
pub use regression::{fnv1a_64_hex, run_regression_suite, RegressionReport, SceneRegressionResult};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BenchAllReport {
    pub pass: bool,
    pub profile: ProfileReport,
    pub regression: RegressionReport,
}

pub fn run_all(
    iters: usize,
    worker_script: Option<&std::path::Path>,
) -> Result<BenchAllReport, String> {
    let profile = run_profile_suite(iters, worker_script)?;
    let regression = run_regression_suite()?;
    let pass = profile.pass && regression.pass;
    Ok(BenchAllReport {
        pass,
        profile,
        regression,
    })
}
