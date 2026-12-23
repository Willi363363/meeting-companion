//! Latence de la transcription : du moment où la parole
//! s'arrête à l'affichage du texte.

use serde_json::{Value, json};

/// Percentile par interpolation linéaire (p entre 0 et 100).
pub fn percentile(values: &[f64], p: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut s = values.to_vec();
    s.sort_by(f64::total_cmp);
    let k = (s.len() - 1) as f64 * p / 100.0;
    let lo = k as usize;
    let hi = (lo + 1).min(s.len() - 1);
    s[lo] + (s[hi] - s[lo]) * (k - lo as f64)
}

fn median(v: &[f64]) -> f64 {
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    let n = s.len();
    if n % 2 == 1 { s[n / 2] } else { (s[n / 2 - 1] + s[n / 2]) / 2.0 }
}

fn r(x: f64, digits: i32) -> f64 {
    let f = 10f64.powi(digits);
    (x * f).round() / f
}

#[derive(Default)]
pub struct LatencyStats {
    latency: Vec<f64>,
    compute: Vec<f64>,
    audio: Vec<f64>,
}

impl LatencyStats {
    pub fn add(&mut self, latency: f64, compute: f64, audio: f64) {
        self.latency.push(latency);
        self.compute.push(compute);
        self.audio.push(audio);
    }

    pub fn summary(&self) -> Value {
        if self.latency.is_empty() {
            return json!({"phrases": 0});
        }
        json!({
            "phrases": self.latency.len(),
            "latence_mediane_s": r(median(&self.latency), 2),
            "latence_p90_s": r(percentile(&self.latency, 90.0), 2),
            "latence_max_s": r(self.latency.iter().copied().fold(f64::MIN, f64::max), 2),
            "calcul_median_s": r(median(&self.compute), 2),
            "rtf": r(self.compute.iter().sum::<f64>() / self.audio.iter().sum::<f64>().max(1e-9), 3),
        })
    }

    pub fn describe(&self) -> String {
        let s = self.summary();
        if s["phrases"] == 0 {
            return "aucune phrase transcrite".into();
        }
        format!(
            "{} phrases · latence médiane {} s, 90 % sous {} s (max {} s) · calcul {:.2}× le temps réel",
            s["phrases"],
            s["latence_mediane_s"],
            s["latence_p90_s"],
            s["latence_max_s"],
            s["rtf"].as_f64().unwrap_or(0.0)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary() {
        let mut s = LatencyStats::default();
        assert_eq!(s.describe(), "aucune phrase transcrite");
        for (l, c, a) in [(1.0, 0.2, 2.0), (2.0, 0.4, 4.0), (3.0, 0.6, 6.0)] {
            s.add(l, c, a);
        }
        let v = s.summary();
        assert_eq!(v["latence_mediane_s"], 2.0);
        assert_eq!(v["latence_p90_s"], 2.8);
        assert_eq!(v["rtf"], 0.1);
        assert_eq!(percentile(&[1.0, 2.0, 3.0, 4.0], 50.0), 2.5);
    }
}
