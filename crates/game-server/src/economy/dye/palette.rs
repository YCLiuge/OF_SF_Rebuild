use crate::proto::OutfitDyeParam;
use anyhow::{ensure, Context, Result};
use rand::Rng;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::OnceLock,
};

pub(super) struct Colors {
    pub dyes: BTreeMap<u32, Option<[u32; 3]>>,
    pub outfits: BTreeSet<u32>,
    pub sweep: BTreeSet<u32>,
    pub slots: u32,
    pub slot_price: (u32, i64),
    pub custom_price: (u32, i64),
    pub threshold: u32,
    pub bonus: u32,
    pixels: Vec<(u32, u32, Vec<u8>)>,
}
static COLORS: OnceLock<Colors> = OnceLock::new();
pub(super) fn get() -> &'static Colors {
    COLORS.get().expect("loaded national dye catalog")
}

pub(crate) fn load(root: &Path) -> Result<()> {
    if COLORS.get().is_some() {
        return Ok(());
    }
    fn rows(root: &Path, file: &str, group: &str) -> Result<Vec<Value>> {
        let v: Value = serde_json::from_slice(&std::fs::read(
            root.join("data").join(format!("{file}.json")),
        )?)?;
        v[group]["datas"]
            .as_array()
            .cloned()
            .context("missing dye table")
    }
    let globals: BTreeMap<_, _> = rows(root, "GlobalConfig", "config")?
        .into_iter()
        .filter_map(|r| {
            Some((
                r["key"].as_str()?.to_owned(),
                r["values"][0].as_str()?.to_owned(),
            ))
        })
        .collect();
    let number = |key: &str| -> Result<u32> {
        Ok(globals.get(key).context("missing dye setting")?.parse()?)
    };
    let cost = |key: &str| -> Result<(u32, i64)> {
        let (item, n) = globals
            .get(key)
            .context("missing dye cost")?
            .split_once(':')
            .context("invalid dye cost")?;
        Ok((item.parse()?, n.parse()?))
    };
    let n = |r: &Value, key: &str| r[key].as_u64().unwrap_or(0) as u32;
    let mut pixels = vec![];
    for i in 1..=4 {
        let bytes = std::fs::read(root.join("swirlnoisetexture").join(format!("{i}.png")))?;
        let mut img = png::Decoder::new(bytes.as_slice()).read_info()?;
        ensure!(
            img.info().width > 0
                && img.info().height > 0
                && u64::from(img.info().width) * u64::from(img.info().height) <= 65536,
            "dye texture dimensions"
        );
        let mut raw = vec![0; img.output_buffer_size()];
        let info = img.next_frame(&mut raw)?;
        ensure!(
            info.color_type == png::ColorType::Rgb && info.bit_depth == png::BitDepth::Eight,
            "dye texture format"
        );
        pixels.push((info.width, info.height, raw));
    }
    let dyes = rows(root, "DyeStuff", "dye_data")?
        .into_iter()
        .map(|r| {
            (
                n(&r, "i_d"),
                (n(&r, "new_dye_type") != 0)
                    .then(|| [n(&r, "color_r"), n(&r, "color_g"), n(&r, "color_b")]),
            )
        })
        .collect();
    let outfits = rows(root, "Fashion", "fashion_info")?
        .into_iter()
        .filter(|r| r["asset_full_name"].as_str().is_some_and(|s| !s.is_empty()))
        .map(|r| n(&r, "i_d"))
        .collect();
    let sweep = rows(root, "Dungeon", "dungeon")?
        .into_iter()
        .filter(|r| r["is_can_sweep"] == true || n(r, "is_can_sweep") != 0)
        .map(|r| n(&r, "i_d"))
        .collect();
    let _ = COLORS.set(Colors {
        dyes,
        outfits,
        sweep,
        slots: number("Fashion_ColoringPlan_Count")?,
        slot_price: cost("Fashion_ColoringPlan_Price")?,
        custom_price: cost("Fashion_Customize_Color_Price")?,
        threshold: number("Fashion_DyeStuff_Num")?,
        bonus: number("Fashion_dye_ProbabilityAdd")?,
        pixels,
    });
    Ok(())
}
pub(super) fn generate() -> OutfitDyeParam {
    let mut rng = rand::thread_rng();
    let mut v = OutfitDyeParam {
        picture_id: rng.gen_range(1..=4),
        ..Default::default()
    };
    for _ in 0..16 {
        for _ in 0..3 {
            v.params.push(rng.gen_range(0.2..=0.8));
        }
        v.params
            .push(if rng.gen_bool(0.5) { 1.0 } else { -1.0 } * rng.gen_range(0.2..=0.8));
    }
    v
}
pub(super) const SWATCH_COUNT: usize = 5;
pub(super) fn swatches(param: &OutfitDyeParam, y: f32) -> [[u32; 3]; SWATCH_COUNT] {
    let (w, h, pixels) = &get().pixels[param.picture_id as usize - 1];
    let exponent = -1.3f32 * y + 1.5;
    std::array::from_fn(|i| {
        let (mut u, mut v) = ((i + 1) as f32 / (SWATCH_COUNT + 1) as f32, y);
        for p in param.params.chunks_exact(4) {
            let (cx, cy, z, w) = (p[0] as f32, p[1] as f32, p[2] as f32, p[3] as f32);
            if w <= 0.0 {
                continue;
            }
            let (x, y, rad) = (u - cx, v - cy, w / 2.0);
            let dist = (x * x + y * y).sqrt();
            if dist >= rad {
                continue;
            }
            let angle = 5. * z.abs() * (-dist / rad).exp();
            let t = (angle - angle * (dist / rad)) * z.signum();
            let (s, c) = t.sin_cos();
            u = x * c - y * s + cx;
            v = x * s + y * c + cy;
        }
        let x = (*w - 1).min((*w as f32 * (u - u.floor())) as u32);
        let y = (*h - 1).min((*h as f32 * (v - v.floor())) as u32);
        let offset = (3 * ((*h - 1 - y) * w + x)) as usize;
        std::array::from_fn(|ch| {
            ((f64::from((f32::from(pixels[offset + ch]) / 255.0).powf(exponent)) * 255.0)
                .round_ties_even()) as u32
        })
    })
}
