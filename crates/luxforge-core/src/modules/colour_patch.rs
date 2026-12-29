//! The colour a pick on the photograph reads: a small patch of the stage a layer receives.
use super::StageContext;
use crate::{Error, colour::oklab};
use serde_json::{Map, Value};

/// The least Oklab chroma, in hundredths, a picked colour has a clear hue at.
pub(super) const LEAST_CHROMA: f64 = 2.0;

/// The mean, in Oklab, of the 5x5 patch around the named pixel of the stage before `index`.
pub(super) fn mean(
    query: &str,
    parameters: &Map<String, Value>,
    index: usize,
    context: &StageContext<'_>,
) -> Result<oklab::Oklab, Error> {
    linear_mean(query, parameters, index, context).map(oklab::to_oklab)
}

/// [`mean`] in linear RGB.
pub(super) fn linear_mean(
    query: &str,
    parameters: &Map<String, Value>,
    index: usize,
    context: &StageContext<'_>,
) -> Result<[f32; 3], Error> {
    let coordinate = |name: &str| {
        parameters
            .get(name)
            .and_then(Value::as_i64)
            .ok_or_else(|| Error::validation(format!("{query} needs an integer {name}")))
    };
    let (x, y) = (coordinate("x")?, coordinate("y")?);
    let stage = context.stage_before(index)?;
    let (width, height) = (i64::from(stage.width), i64::from(stage.height));
    let outside = || {
        Error::validation(format!(
            "outside the stage: ({x}, {y}) is not inside the {width}x{height} stage this layer receives"
        ))
    };
    if !(0..width).contains(&x) || !(0..height).contains(&y) {
        return Err(outside());
    }
    let mut sum = [0.0; 3];
    let mut count = 0.0;
    for row in (y - 2).max(0)..=(y + 2).min(height - 1) {
        for column in (x - 2).max(0)..=(x + 2).min(width - 1) {
            let pixel = context
                .input_before(index, column as u32, row as u32)?
                .ok_or_else(outside)?;
            for (total, value) in sum.iter_mut().zip(pixel) {
                *total += value;
            }
            count += 1.0;
        }
    }
    let mean = sum.map(|total: f64| (total / count) as f32);
    if mean.iter().any(|value| !value.is_finite()) {
        return Err(Error::validation("this place holds no finite colour"));
    }
    Ok(mean)
}
