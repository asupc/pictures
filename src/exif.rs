//! EXIF / GPS 解析（基于 kamadak-exif 纯 Rust 实现）。

use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use exif::{Field, In, Tag, Value};

#[derive(Debug, Clone, Default)]
pub struct ExifInfo {
    pub make: Option<String>,
    pub model: Option<String>,
    pub lens: Option<String>,
    pub f_number: Option<String>,
    pub exposure_time: Option<String>,
    pub iso: Option<String>,
    pub focal_length: Option<String>,
    pub datetime_original: Option<String>,
    pub gps_lat: Option<f64>,
    pub gps_lat_ref: Option<String>,
    pub gps_lng: Option<f64>,
    pub gps_lng_ref: Option<String>,
}

impl ExifInfo {
    pub fn has_any(&self) -> bool {
        self.make.is_some()
            || self.model.is_some()
            || self.lens.is_some()
            || self.f_number.is_some()
            || self.exposure_time.is_some()
            || self.iso.is_some()
            || self.focal_length.is_some()
            || self.datetime_original.is_some()
    }

    /// GPS 十进制格式化文本，例如 `34.994856`
    pub fn gps_text(&self) -> Option<String> {
        if let (Some(lat), Some(lng)) = (self.gps_lat, self.gps_lng) {
            Some(format!(
                "纬度：{:.6}° ({})\r\n经度：{:.6}° ({})",
                lat,
                self.gps_lat_ref.as_deref().unwrap_or("N"),
                lng,
                self.gps_lng_ref.as_deref().unwrap_or("E")
            ))
        } else {
            None
        }
    }

    /// 复制坐标用文本：`34.994856, 135.784744`
    pub fn gps_plain(&self) -> Option<String> {
        if let (Some(lat), Some(lng)) = (self.gps_lat, self.gps_lng) {
            Some(format!("{:.6}, {:.6}", lat, lng))
        } else {
            None
        }
    }
}

fn ascii_field(exif: &exif::Exif, tag: Tag) -> Option<String> {
    let f = exif.get_field(tag, In::PRIMARY)?;
    let s = match &f.value {
        Value::Ascii(v) => {
            let joined: Vec<String> = v
                .iter()
                .map(|b| String::from_utf8_lossy(b).trim_matches('\0').trim().to_string())
                .collect();
            joined.join(" ")
        }
        _ => f.display_value().to_string(),
    };
    let s = s.trim().trim_matches('"').trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

fn rational_of(f: &Field) -> Option<(f64, exif::Rational)> {
    match &f.value {
        Value::Rational(v) => v.first().map(|r| (r.to_f64(), *r)),
        _ => None,
    }
}

fn int_of(f: &Field) -> Option<i64> {
    match &f.value {
        Value::Short(v) => v.first().map(|x| *x as i64),
        Value::Long(v) => v.first().map(|x| *x as i64),
        Value::SShort(v) => v.first().map(|x| *x as i64),
        Value::SLong(v) => v.first().map(|x| *x as i64),
        Value::Rational(v) => v.first().map(|r| r.to_f64().round() as i64),
        _ => None,
    }
}

fn trim_float(v: f64, decimals: usize) -> String {
    let s = format!("{:.*}", decimals, v);
    if s.contains('.') {
        let s = s.trim_end_matches('0').trim_end_matches('.').to_string();
        s
    } else {
        s
    }
}

fn gps_coord(exif: &exif::Exif, tag: Tag) -> Option<f64> {
    let f = exif.get_field(tag, In::PRIMARY)?;
    match &f.value {
        Value::Rational(v) if v.len() >= 3 => {
            let d = v[0].to_f64();
            let m = v[1].to_f64();
            let s = v[2].to_f64();
            let val = d + m / 60.0 + s / 3600.0;
            if val.is_finite() {
                Some(val)
            } else {
                None
            }
        }
        Value::Rational(v) if v.len() == 1 => Some(v[0].to_f64()),
        _ => None,
    }
}

/// 读取文件的 EXIF 信息；解析失败返回 None
pub fn parse(path: &Path) -> Option<ExifInfo> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::new(file);
    let exif = exif::Reader::new().read_from_container(&mut reader).ok()?;
    let mut info = ExifInfo::default();

    info.make = ascii_field(&exif, Tag::Make);
    info.model = ascii_field(&exif, Tag::Model);
    info.lens = ascii_field(&exif, Tag::LensModel)
        .or_else(|| ascii_field(&exif, Tag::LensMake))
        .filter(|s| !s.eq_ignore_ascii_case("unknown"));
    info.datetime_original = ascii_field(&exif, Tag::DateTimeOriginal)
        .or_else(|| ascii_field(&exif, Tag::DateTimeDigitized))
        .or_else(|| ascii_field(&exif, Tag::DateTime));

    if let Some(f) = exif.get_field(Tag::FNumber, In::PRIMARY) {
        if let Some((v, _)) = rational_of(f) {
            if v > 0.0 {
                info.f_number = Some(format!("f/{}", trim_float(v, 1)));
            }
        }
    }

    if let Some(f) = exif.get_field(Tag::ExposureTime, In::PRIMARY) {
        if let Some((v, r)) = rational_of(f) {
            if v > 0.0 && r.denom > 0 && r.num > 0 {
                if v < 1.0 {
                    let denom = (r.denom as f64 / r.num as f64).round() as u64;
                    info.exposure_time = Some(format!("1/{}", denom.max(1)));
                } else {
                    info.exposure_time = Some(format!("{} 秒", trim_float(v, 1)));
                }
            }
        }
    }

    let iso_field = exif
        .get_field(Tag::PhotographicSensitivity, In::PRIMARY)
        .or_else(|| exif.get_field(Tag::ISOSpeed, In::PRIMARY));
    if let Some(f) = iso_field {
        if let Some(n) = int_of(f) {
            if n > 0 {
                info.iso = Some(format!("ISO {}", n));
            }
        }
    }

    if let Some(f) = exif.get_field(Tag::FocalLength, In::PRIMARY) {
        if let Some((v, _)) = rational_of(f) {
            if v > 0.0 {
                info.focal_length = Some(format!("{} mm", trim_float(v, 1)));
            }
        }
    }

    // GPS
    let lat = gps_coord(&exif, Tag::GPSLatitude);
    let lng = gps_coord(&exif, Tag::GPSLongitude);
    let lat_ref = ascii_field(&exif, Tag::GPSLatitudeRef)
        .map(|s| s.to_uppercase())
        .and_then(|s| s.chars().next())
        .map(|c| c.to_string())
        .or_else(|| lat.map(|_| "N".to_string()));
    let lng_ref = ascii_field(&exif, Tag::GPSLongitudeRef)
        .map(|s| s.to_uppercase())
        .and_then(|s| s.chars().next())
        .map(|c| c.to_string())
        .or_else(|| lng.map(|_| "E".to_string()));

    if let (Some(mut la), Some(mut lo)) = (lat, lng) {
        if lat_ref.as_deref() == Some("S") {
            la = -la.abs();
        }
        if lng_ref.as_deref() == Some("W") {
            lo = -lo.abs();
        }
        info.gps_lat = Some(la);
        info.gps_lng = Some(lo);
        info.gps_lat_ref = lat_ref;
        info.gps_lng_ref = lng_ref;
    }

    Some(info)
}
