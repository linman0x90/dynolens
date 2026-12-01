//! Raw ECU integers -> real units, using the conversion table found in NSP.

pub use crate::units_table::unit_type_name;
use crate::units_table::{UnitVariant, UNIT_TABLE};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub enum UnitSystem {
    #[default]
    Metric,
    Imperial,
}

/// Values at or below this are the ECU's "no value" codes (no signal, open circuit...).
pub const INVALID_RAW: i32 = -2_147_483_000;

fn find(code: u16, idx: u8) -> Option<&'static UnitVariant> {
    UNIT_TABLE.iter().find(|v| v.code == code && v.idx == idx)
}

/// Which variant of a unit type to show for the chosen unit system.
fn variant_for(code: u16, system: UnitSystem) -> Option<&'static UnitVariant> {
    let preferred: u8 = match system {
        UnitSystem::Metric => match code {
            11 => 1, // Time_us -> ms
            3 => 0,  // Pressure -> kPa gauge
            _ => 0,
        },
        UnitSystem::Imperial => match code {
            5 => 1,          // Temperature -> °F
            4 | 78 => 1,     // Speed, GearRatio -> mph
            3 => 5,          // Pressure -> psi (gauge)
            27 => 5,         // AbsPressure -> psi (abs)
            87 | 72 => 1,    // Power hp, Torque ft·lb
            45 | 25 => 1,    // Long / short distance
            20 => 1,         // Acceleration -> g
            51 | 71 => 1,    // Fuel volume -> gal
            11 => 1,
            _ => 0,
        },
    };
    find(code, preferred).or_else(|| find(code, 0))
}

#[derive(Clone, Copy)]
pub struct Converter {
    pts: [(f64, f64); 8],
    n: usize,
    pub unit: &'static str,
    pub decimals: i8,
}

impl Converter {
    pub fn identity() -> Converter {
        let mut pts = [(0.0, 0.0); 8];
        pts[1] = (1.0, 1.0);
        Converter { pts, n: 2, unit: "", decimals: -1 }
    }

    pub fn for_type(code: u16, system: UnitSystem) -> Converter {
        let Some(v) = variant_for(code, system) else { return Converter::identity() };
        let mut seg: Vec<(f64, f64)> = v.pts.to_vec();
        seg.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
        seg.dedup_by(|a, b| a.0 == b.0);
        if seg.len() < 2 || seg.len() > 8 {
            return Converter { unit: v.unit.trim(), decimals: v.dp, ..Converter::identity() };
        }
        let mut pts = [(0.0, 0.0); 8];
        for (i, p) in seg.iter().enumerate() {
            pts[i] = *p;
        }
        Converter { pts, n: seg.len(), unit: v.unit.trim(), decimals: v.dp }
    }

    /// Piecewise-linear through the table points (two points for nearly every unit),
    /// extrapolating past the ends.
    pub fn convert(&self, raw: f64) -> f64 {
        let mut i = 0;
        while i + 2 < self.n && raw > self.pts[i + 1].0 {
            i += 1;
        }
        let (r0, v0) = self.pts[i];
        let (r1, v1) = self.pts[i + 1];
        v0 + (raw - r0) * (v1 - v0) / (r1 - r0)
    }

    pub fn convert_raw(&self, raw: i32) -> f64 {
        if raw <= INVALID_RAW {
            f64::NAN
        } else {
            self.convert(raw as f64)
        }
    }

    pub fn format(&self, v: f64) -> String {
        if v.is_nan() {
            return "—".into();
        }
        let dp = if self.decimals < 0 { 0 } else { self.decimals as usize };
        format!("{:.*}", dp, v)
    }
}
