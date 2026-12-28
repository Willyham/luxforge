const LORA_PROMPT: &str = "Remove the highlighted object from the scene";
pub fn outlined(rgb: &[u8], hole: &[bool], width: usize, height: usize) -> Vec<u8> {
    let mut out = rgb.to_vec();
    let side = width.min(height);
    let (pad, thickness) = (side / 64, (side / 256).max(2));
    let (mut x0, mut y0, mut x1, mut y1) = (width, height, 0, 0);
    for (i, _) in hole.iter().enumerate().filter(|(_, h)| **h) {
        let (y, x) = (i / width, i % width);
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x);
        y1 = y1.max(y);
    }
    if x0 > x1 {
        return out;
    }
    let (x0, y0) = (x0.saturating_sub(pad), y0.saturating_sub(pad));
    let (x1, y1) = ((x1 + pad).min(width - 1), (y1 + pad).min(height - 1));
    for y in y0..=y1 {
        for x in x0..=x1 {
            let edge = x < x0 + thickness
                || x + thickness > x1
                || y < y0 + thickness
                || y + thickness > y1;
            if edge {
                out[(y * width + x) * 3..(y * width + x) * 3 + 3].copy_from_slice(&[255, 0, 0]);
            }
        }
    }
    out
}


use std::{path::Path, time::Instant};
#[path = "../../../crates/luxforge-diffusion/src/native.rs"]
#[allow(dead_code, unsafe_code)]
mod native;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let d = Path::new(&a[1]);
    native::set_log_level(std::env::var("LOG").ok().and_then(|v| v.parse().ok()).unwrap_or(3));
    let mut c = native::Context::open(&native::OpenOptions { diffusion_model: &d.join("t.gguf"), vae: &d.join("vae.safetensors"), llm: None, tokenizer: None, threads: 0, flash_attn: true }).unwrap();
    c.supply_condition(LORA_PROMPT, Some(&d.join("cond.lfsdcond"))).unwrap();
    let steps: i32 = std::env::var("STEPS").ok().and_then(|v| v.parse().ok()).unwrap_or(4);
    for spec in &a[3..] {
        let p: Vec<&str> = spec.split(':').collect();
        let im = image::open(p[1]).unwrap().to_rgb8();
        let m = image::open(p[2]).unwrap().to_luma8();
        let (w, h) = im.dimensions();
        let hole: Vec<bool> = m.iter().map(|&v| v > 127).collect();
        let reference = outlined(&im, &hole, w as usize, h as usize);
        let mut init = im.to_vec();
        for (i, _) in hole.iter().enumerate().filter(|(_, h)| **h) { init[i * 3..i * 3 + 3].copy_from_slice(&[128; 3]); }
        let mask: Vec<u8> = hole.iter().map(|&h| if h { 255 } else { 0 }).collect();
        let part = |i: usize, or: i64| p.get(i).map_or(or, |v| v.parse().unwrap());
        // SAFETY: the lab's only thread.
        unsafe { std::env::set_var("LF_LAB_WHOLE_STEPS", part(5, 0).to_string()) };
        let t = Instant::now();
        let mut last = Instant::now();
        let r = c.generate_watched(&native::Request { init: &init, mask: Some(&mask), width: w, height: h, reference: Some((&reference, w, h)), prompt: LORA_PROMPT, lora: Some((&d.join("lora.safetensors"), 1.0)), steps, cfg_scale: 1.0, strength: 1.0, seed: part(6, 7), sample_method: None, token_margin: p[3].parse::<i32>().ok().and_then(|m| u32::try_from(m).ok()), reuse_reference: p[4] == "1" }, &mut |s, n, _| { println!("  step {s}/{n} {:.1}s", last.elapsed().as_secs_f32()); last = Instant::now(); }, &|| false).unwrap();
        println!("{spec} {:.1}s", t.elapsed().as_secs_f32());
        image::RgbImage::from_raw(w, h, r).unwrap().save(format!("{}/{}.png", a[2], p[0])).unwrap();
    }
}
