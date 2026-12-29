//! Importer tests over the synthetic fixtures in `fixtures/presets/` and malformed input. Every
//! fixture asserts the exact settings, the exact report, reasons included, and the origin.
use super::*;
use crate::modules::TestModule;
use crate::{ActionDescriptor, Availability, ModuleDescriptor, ParameterDescriptor};
use serde_json::json;
use std::time::Instant;

const DEVELOP: &str = include_str!("../../../../fixtures/presets/develop.xmp");
const DEVELOP_PREFIX: &str = include_str!("../../../../fixtures/presets/develop-prefix.xmp");
const PROFILE: &str = include_str!("../../../../fixtures/presets/profile.xmp");
const LEGACY: &str = include_str!("../../../../fixtures/presets/legacy.xmp");
const OUT_OF_RANGE: &str = include_str!("../../../../fixtures/presets/out-of-range.xmp");
const SIDECAR: &str = include_str!("../../../../fixtures/presets/sidecar.xmp");
const FADED: &str = include_str!("../../../../fixtures/presets/faded.lrtemplate");
const SOFT_FILM: &str = include_str!("../../../../fixtures/presets/soft-film.lfpreset");
const CURVE_XMP: &str = include_str!("../../../../fixtures/presets/curve.xmp");
const CURVE_17: &str = include_str!("../../../../fixtures/presets/curve-17-points.xmp");
const CURVE_DECREASING: &str =
    include_str!("../../../../fixtures/presets/curve-decreasing.lrtemplate");
const CURVE_DISABLED: &str = include_str!("../../../../fixtures/presets/curve-disabled.xmp");

fn registry() -> ModuleRegistry {
    ModuleRegistry::builtin()
}

#[test]
fn lightroom_perspective_keys_are_unsupported_as_different_model() {
    let keys = [
        "PerspectiveUpright",
        "PerspectiveVertical",
        "PerspectiveHorizontal",
        "PerspectiveRotate",
        "PerspectiveAspect",
        "PerspectiveX",
        "PerspectiveY",
        "PerspectiveScale",
    ];
    let settings = keys
        .iter()
        .map(|key| format!("{key} = 110"))
        .collect::<Vec<_>>()
        .join(", ");
    let preset = inspect_preset(&settings_template(&settings), None, &registry()).unwrap();
    assert!(preset.settings.is_empty());
    assert_eq!(preset.report.unsupported.len(), keys.len());
    for row in preset.report.unsupported {
        assert!(keys.contains(&row.setting.as_str()));
        assert_eq!(row.reason.as_deref(), Some("different perspective model"));
    }
}

/// A mapped setting's report entry. `applied` is the value transfer's number; for a setting the
/// Lightroom alignment has calibrated, the entry is that number through the frozen map, naming the
/// calibrated rule.
fn mapped(setting: &str, value: &str, action: &str, field: &str, applied: Value) -> MappedSetting {
    let (applied, rule) = match (calibration::calibration(setting), applied.as_f64()) {
        (Some(map), Some(number)) => (
            Value::from(map.convert(number).expect("a calibrated value")),
            Some(calibration::rule()),
        ),
        _ => (applied, None),
    };
    MappedSetting {
        setting: setting.into(),
        value: value.into(),
        action: action.into(),
        field: Some(field.into()),
        applied,
        rule,
    }
}

fn neutral(setting: &str, value: &str) -> ReportedSetting {
    ReportedSetting {
        setting: setting.into(),
        value: value.into(),
        reason: None,
    }
}

fn because(setting: &str, value: &str, reason: &str) -> ReportedSetting {
    ReportedSetting {
        setting: setting.into(),
        value: value.into(),
        reason: Some(reason.into()),
    }
}

/// Expected `set-mixer` fields, each calibrated number through its frozen map as [`object`] does.
fn mixer_object(fields: Value) -> Map<String, Value> {
    object(json!({"set-mixer": fields}))["set-mixer"]
        .as_object()
        .expect("the mixer's fields")
        .clone()
}

/// An object as written, for an expectation no Lightroom calibration touches.
fn plain(value: Value) -> Map<String, Value> {
    value.as_object().expect("an object").clone()
}

/// An expected settings set: each value-transfer number on a field the Lightroom alignment has
/// calibrated is the number through its frozen map, as the importer writes it.
fn object(value: Value) -> Map<String, Value> {
    let mut settings = value.as_object().expect("an object").clone();
    for map in calibration::Calibration::all() {
        if let Some(number) = settings
            .get_mut(&map.action)
            .and_then(|fields| fields.get_mut(&map.field))
            .filter(|number| number.is_number())
        {
            let written = number.as_f64().expect("a number");
            *number = Value::from(map.convert(written).expect("a calibrated value"));
        }
    }
    settings
}

fn expect_error(result: Result<ImportedPreset, Error>, kind: ErrorKind, detail: &str) {
    let error = result.expect_err("the input is refused");
    assert_eq!(error.kind, kind, "{error}");
    assert!(error.detail.contains(detail), "{error}");
}

const CURVE_SATURATION: &str = "Luxforge's tone curve changes no saturation";
const CURVE_NAME: &str = "names a curve whose points are not in the preset";
const PROFILES: &str = "Luxforge has no profiles";
const CROP: &str = "crop belongs to one photo, not to a preset";

/// Lightroom's 0–255 points as the Tone curve's luminance points: each coordinate over 255.
fn unit(points: &[[f64; 2]]) -> Value {
    Value::Array(
        points
            .iter()
            .map(|[x, y]| json!([x / 255.0, y / 255.0]))
            .collect(),
    )
}

/// The report entry of a mapped `ToneCurvePV2012`.
fn curve_mapped(value: &str, points: &[[f64; 2]]) -> MappedSetting {
    mapped(
        "ToneCurvePV2012",
        value,
        "set-curve",
        "luminance",
        unit(points),
    )
}

/// The report entry of a mapped channel curve.
fn channel_mapped(setting: &str, value: &str, field: &str, points: &[[f64; 2]]) -> MappedSetting {
    mapped(setting, value, "set-curve", field, unit(points))
}

/// A modern template whose only curve setting is `ToneCurvePV2012` written as `curve`, beside an
/// exposure that maps, so the import stands on its own.
fn curve_template(curve: &str) -> ImportedPreset {
    inspect_preset(
        &settings_template(&format!(
            "ProcessVersion = \"15.4\", Exposure2012 = 0.1, ToneCurvePV2012 = {curve}"
        )),
        None,
        &registry(),
    )
    .unwrap()
}

/// The reason a template's `ToneCurvePV2012` is refused with, having checked that nothing else
/// of the curve reached the settings.
fn curve_refusal(curve: &str) -> String {
    let preset = curve_template(curve);
    assert_eq!(
        preset.settings,
        object(json!({"set-basic": {"exposure": 0.1}})),
        "{curve}"
    );
    assert!(preset.report.neutral.is_empty(), "{curve}");
    assert!(preset.report.unsupported.is_empty(), "{curve}");
    match &preset.report.refused[..] {
        [entry] if entry.setting == "ToneCurvePV2012" => entry.reason.clone().unwrap(),
        other => panic!("{curve}: refused {other:?}"),
    }
}

fn develop_report(format: &str) -> ImportReport {
    ImportReport {
        format: format.into(),
        process_version: Some("11.0".into()),
        mapped: vec![
            mapped("Blacks2012", "-6", "set-basic", "blacks", json!(-6)),
            mapped("Clarity2012", "+10", "set-presence", "clarity", json!(10)),
            mapped("Contrast2012", "+12", "set-basic", "contrast", json!(12)),
            mapped(
                "ConvertToGrayscale",
                "False",
                "set-mixer",
                "black-and-white",
                json!(false),
            ),
            mapped("Dehaze", "+5", "set-presence", "dehaze", json!(5)),
            mapped(
                "Exposure2012",
                "+0.35",
                "set-basic",
                "exposure",
                json!(0.35),
            ),
            mapped(
                "Highlights2012",
                "-40",
                "set-basic",
                "highlights",
                json!(-40),
            ),
            mapped(
                "HueAdjustmentOrange",
                "0",
                "set-mixer",
                "orange-hue",
                json!(0),
            ),
            mapped("HueAdjustmentRed", "+4", "set-mixer", "red-hue", json!(4)),
            mapped(
                "IncrementalTemperature",
                "+7",
                "set-basic",
                "temperature",
                json!(7),
            ),
            mapped("IncrementalTint", "-3", "set-basic", "tint", json!(-3)),
            mapped(
                "LuminanceAdjustmentGreen",
                "-12.5",
                "set-mixer",
                "green-luminance",
                json!(-12.5),
            ),
            mapped(
                "LuminanceAdjustmentOrange",
                "+6",
                "set-mixer",
                "orange-luminance",
                json!(6),
            ),
            mapped(
                "PostCropVignetteAmount",
                "-18",
                "set-vignette",
                "amount",
                json!(-18),
            ),
            mapped(
                "PostCropVignetteFeather",
                "60",
                "set-vignette",
                "feather",
                json!(60),
            ),
            mapped(
                "PostCropVignetteHighlightContrast",
                "0",
                "set-vignette",
                "highlights",
                json!(0),
            ),
            mapped(
                "PostCropVignetteMidpoint",
                "40",
                "set-vignette",
                "midpoint",
                json!(40),
            ),
            mapped(
                "PostCropVignetteRoundness",
                "0",
                "set-vignette",
                "roundness",
                json!(0),
            ),
            mapped("Saturation", "-5", "set-basic", "saturation", json!(-5)),
            mapped(
                "SaturationAdjustmentBlue",
                "-20",
                "set-mixer",
                "blue-saturation",
                json!(-20),
            ),
            mapped("Shadows2012", "+25", "set-basic", "shadows", json!(25)),
            // A Camera Raw 16.0 document: its split toning is Color Grading's, transferred field
            // by field, the hue kept at zero saturation.
            mapped(
                "SharpenDetail",
                "25",
                "set-detail",
                "sharpen-detail",
                json!(25),
            ),
            mapped(
                "SharpenEdgeMasking",
                "0",
                "set-detail",
                "sharpen-masking",
                json!(0),
            ),
            mapped("SharpenRadius", "+1.0", "set-detail", "radius", json!(1.0)),
            mapped("Sharpness", "40", "set-detail", "sharpening", json!(40)),
            mapped(
                "SplitToningBalance",
                "0",
                "set-mixer",
                "grade-balance",
                json!(0),
            ),
            mapped(
                "SplitToningHighlightHue",
                "45",
                "set-mixer",
                "grade-highlights-hue",
                json!(45),
            ),
            mapped(
                "SplitToningHighlightSaturation",
                "12",
                "set-mixer",
                "grade-highlights-saturation",
                json!(12),
            ),
            mapped(
                "SplitToningShadowHue",
                "220",
                "set-mixer",
                "grade-shadows-hue",
                json!(220),
            ),
            mapped(
                "SplitToningShadowSaturation",
                "0",
                "set-mixer",
                "grade-shadows-saturation",
                json!(0),
            ),
            mapped("Texture", "+15", "set-presence", "texture", json!(15)),
            curve_mapped(
                "0, 0; 64, 56; 192, 200; 255, 255",
                &[[0.0, 0.0], [64.0, 56.0], [192.0, 200.0], [255.0, 255.0]],
            ),
            channel_mapped(
                "ToneCurvePV2012Red",
                "0, 0; 255, 255",
                "red",
                &[[0.0, 0.0], [255.0, 255.0]],
            ),
            mapped("Vibrance", "+20", "set-basic", "vibrance", json!(20)),
            mapped("Whites2012", "+8", "set-basic", "whites", json!(8)),
        ],
        neutral: vec![
            neutral("AutoLateralCA", "0"),
            neutral("CameraProfile", "Adobe Standard"),
            neutral("GrainAmount", "0"),
            neutral("GrainFrequency", "50"),
            neutral("GrainSize", "25"),
            neutral("LensProfileEnable", "0"),
            neutral(
                "Look",
                "Name=Adobe Color, Amount=1, UUID=0A1B2C3D4E5F60718293A4B5C6D7E8F9, \
                 SupportsAmount=false, SupportsMonochrome=false, SupportsOutputReferred=false, \
                 Stubbed=true, Group=Profiles",
            ),
            neutral("PostCropVignetteStyle", "1"),
            neutral("ToneCurveName2012", "Custom"),
            neutral("WhiteBalance", "Custom"),
        ],
        unsupported: vec![because("SyntheticFutureControl", "3", "not recognised")],
        refused: vec![],
        derived: Vec::new(),
    }
}

fn develop_settings() -> Map<String, Value> {
    object(json!({
        "set-basic": {
            "blacks": -6, "contrast": 12, "exposure": 0.35, "highlights": -40,
            "saturation": -5, "shadows": 25, "temperature": 7, "tint": -3,
            "vibrance": 20, "whites": 8
        },
        "set-curve": {
            "luminance": unit(&[[0.0, 0.0], [64.0, 56.0], [192.0, 200.0], [255.0, 255.0]]),
            "red": unit(&[[0.0, 0.0], [255.0, 255.0]])
        },
        "set-detail": {"radius": 1.0, "sharpen-detail": 25, "sharpen-masking": 0, "sharpening": 40},
        "set-mixer": {
            "black-and-white": false, "blue-saturation": -20, "green-luminance": -12.5, "orange-hue": 0,
            "orange-luminance": 6, "red-hue": 4, "grade-balance": 0,
            "grade-highlights-hue": 45, "grade-highlights-saturation": 12,
            "grade-shadows-hue": 220, "grade-shadows-saturation": 0
        },
        "set-presence": {"clarity": 10, "dehaze": 5, "texture": 15},
        "set-vignette": {"amount": -18, "feather": 60, "highlights": 0, "midpoint": 40, "roundness": 0}
    }))
}

#[test]
fn an_xmp_develop_preset_maps_its_values_and_reports_every_other_setting() {
    let preset = parse_preset(DEVELOP, Some("Soft Film.xmp"), &registry()).unwrap();
    assert_eq!(preset.name, "Soft Film");
    assert_eq!(preset.group.as_deref(), Some("Synthetic Looks"));
    assert_eq!(preset.settings, develop_settings());
    assert_eq!(preset.report, develop_report("lightroom-xmp"));
    assert_eq!(
        preset.origin,
        PresetOrigin::LightroomXmp {
            file_name: Some("Soft Film.xmp".into()),
            uuid: Some("5E1F0A2B3C4D4E5F8091A2B3C4D5E6F7".into()),
            process_version: Some("11.0".into()),
            preset_type: Some("Normal".into()),
        }
    );
    assert!(preset.report.partial());
    assert_eq!(
        preset.report.counts(),
        ReportCounts {
            mapped: 34,
            neutral: 11,
            unsupported: 1,
            refused: 0
        }
    );
}

#[test]
fn another_namespace_prefix_imports_exactly_like_crs_and_a_decoy_crs_is_ignored() {
    let expected = parse_preset(DEVELOP, None, &registry()).unwrap();
    let preset = parse_preset(DEVELOP_PREFIX, None, &registry()).unwrap();
    assert_eq!(preset, expected);
}

#[test]
fn a_lightroom_profile_is_refused_as_not_a_preset() {
    for result in [
        parse_preset(PROFILE, Some("Chrome.xmp"), &registry()),
        inspect_preset(PROFILE, Some("Chrome.xmp"), &registry()),
    ] {
        expect_error(
            result,
            ErrorKind::UnsupportedInput,
            "Lightroom profiles are not presets",
        );
    }
}

#[test]
fn an_earlier_process_preset_refuses_every_mapped_value_and_so_maps_nothing() {
    let preset = inspect_preset(LEGACY, Some("legacy.xmp"), &registry()).unwrap();
    let earlier = "earlier-process field; Luxforge follows Process 2012";
    let version = "earlier process version 5.7";
    assert_eq!(preset.name, "Legacy Warm");
    assert_eq!(preset.group, None);
    assert!(preset.settings.is_empty());
    assert_eq!(
        preset.report,
        ImportReport {
            format: "lightroom-xmp".into(),
            process_version: Some("5.7".into()),
            mapped: vec![],
            neutral: vec![],
            unsupported: vec![],
            refused: vec![
                because("AutoExposure", "False", earlier),
                because("Brightness", "+50", earlier),
                because("Clarity", "+15", earlier),
                because("Contrast", "+25", earlier),
                because("Exposure", "+0.50", earlier),
                because("FillLight", "10", earlier),
                because("HighlightRecovery", "20", earlier),
                because("Saturation", "+5", version),
                because("Shadows", "5", earlier),
                because("Sharpness", "25", version),
                because(
                    "ToneCurve",
                    "0, 0; 32, 22; 64, 56; 128, 128; 192, 196; 255, 255",
                    earlier
                ),
                because("ToneCurveName", "Medium Contrast", earlier),
                because("Vibrance", "+10", version),
                because("WhiteBalance", "As Shot", version),
            ],
            derived: Vec::new(),
        }
    );
    assert_eq!(
        preset.origin,
        PresetOrigin::LightroomXmp {
            file_name: Some("legacy.xmp".into()),
            uuid: Some("11223344556677889900AABBCCDDEEFF".into()),
            process_version: Some("5.7".into()),
            preset_type: Some("Normal".into()),
        }
    );
    let error = parse_preset(LEGACY, Some("legacy.xmp"), &registry()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::UnsupportedInput);
    assert_eq!(
        error.detail,
        "the preset has no setting Luxforge can apply (0 mapped, 0 neutral, 0 unsupported, 14 \
         refused)"
    );
}

#[test]
fn out_of_range_and_unparsable_values_are_refused_and_never_clamped() {
    let preset = parse_preset(OUT_OF_RANGE, Some("bright.xmp"), &registry()).unwrap();
    assert_eq!(preset.name, "Too Bright");
    assert_eq!(preset.group, None);
    // Lightroom's absolute pair converts through the white it names, together; Custom is then
    // neutral, since the values it names are mapped. The relative temperature is Basic's.
    let [kelvin, tint] = crate::lightroom_to_luxforge(5500.0, 10.0).unwrap();
    assert_eq!(
        preset.settings,
        object(json!({
            "set-basic": {"contrast": -100, "saturation": 100, "shadows": 20, "temperature": 15},
            "set-raw": {"temperature": kelvin, "tint": tint}
        }))
    );
    assert_eq!(
        preset.report,
        ImportReport {
            format: "lightroom-xmp".into(),
            process_version: Some("15.4".into()),
            mapped: vec![
                mapped("Contrast2012", "-100", "set-basic", "contrast", json!(-100)),
                mapped(
                    "IncrementalTemperature",
                    "+15",
                    "set-basic",
                    "temperature",
                    json!(15)
                ),
                mapped("Saturation", "+100", "set-basic", "saturation", json!(100)),
                mapped("Shadows2012", "+20", "set-basic", "shadows", json!(20)),
                mapped(
                    "Temperature",
                    "5500",
                    "set-raw",
                    "temperature",
                    json!(kelvin)
                ),
                mapped("Tint", "+10", "set-raw", "tint", json!(tint)),
            ],
            neutral: vec![neutral("WhiteBalance", "Custom")],
            unsupported: vec![],
            refused: vec![
                because(
                    "Clarity2012",
                    "-100.5",
                    "outside Luxforge's range -100..100"
                ),
                because("Exposure2012", "+6.0", "outside Luxforge's range -5..5"),
                because(
                    "PostCropVignetteMidpoint",
                    "-10",
                    "outside Luxforge's range 0..100"
                ),
                because("Vibrance", "lots", "not a number"),
            ],
            derived: Vec::new(),
        }
    );
    assert_eq!(
        preset.origin,
        PresetOrigin::LightroomXmp {
            file_name: Some("bright.xmp".into()),
            uuid: None,
            process_version: Some("15.4".into()),
            preset_type: Some("Normal".into()),
        }
    );
}

#[test]
fn a_photo_sidecar_imports_like_a_preset_with_its_crop_reported() {
    let preset = parse_preset(SIDECAR, Some("DSC_0001.xmp"), &registry()).unwrap();
    assert_eq!(preset.name, "DSC_0001");
    assert_eq!(preset.group, None);
    // As Shot is the camera's own white balance on a RAW photo and the file's own rendering,
    // Basic's relative pair at 0, on a JPEG; the pair Lightroom writes beside it is that white.
    assert_eq!(
        preset.settings,
        object(json!({
            "set-basic": {"exposure": 0.2, "shadows": 10, "temperature": 0.0, "tint": 0.0},
            "set-detail": {"colour": 25, "colour-detail": 50, "luminance": 0},
            "set-raw": {"white-balance": "as-shot"}
        }))
    );
    let noise = "Luxforge's noise reduction has no such control";
    let lens = "Lightroom lens corrections are not mapped to Luxforge Lens";
    assert_eq!(
        preset.report,
        ImportReport {
            format: "lightroom-xmp".into(),
            process_version: Some("15.4".into()),
            mapped: vec![
                mapped(
                    "ColorNoiseReduction",
                    "25",
                    "set-detail",
                    "colour",
                    json!(25)
                ),
                mapped(
                    "ColorNoiseReductionDetail",
                    "50",
                    "set-detail",
                    "colour-detail",
                    json!(50)
                ),
                mapped("Exposure2012", "+0.20", "set-basic", "exposure", json!(0.2)),
                mapped(
                    "LuminanceSmoothing",
                    "0",
                    "set-detail",
                    "luminance",
                    json!(0)
                ),
                mapped("Shadows2012", "+10", "set-basic", "shadows", json!(10)),
                mapped(
                    "WhiteBalance",
                    "As Shot",
                    "set-raw",
                    "white-balance",
                    json!("as-shot")
                ),
                mapped(
                    "WhiteBalance",
                    "As Shot",
                    "set-basic",
                    "temperature",
                    json!(0.0)
                ),
                mapped("WhiteBalance", "As Shot", "set-basic", "tint", json!(0.0)),
            ],
            neutral: vec![
                neutral("CropAngle", "0"),
                neutral("CropConstrainToWarp", "0"),
                neutral("CropLeft", "0"),
                neutral("CropRight", "1"),
                neutral("LuminanceNoiseReductionDetail", "50"),
                neutral("MaskGroupBasedCorrections", ""),
                neutral("Temperature", "5450"),
                neutral("Tint", "+8"),
            ],
            unsupported: vec![
                because("CameraProfile", "Camera Standard", PROFILES),
                because("ColorNoiseReductionSmoothness", "50", noise),
                because("CropBottom", "0.95", CROP),
                because("CropTop", "0.05", CROP),
                because("HasCrop", "True", CROP),
                because("LensProfileEnable", "1", lens),
                because("LensProfileSetup", "LensDefaults", lens),
            ],
            refused: vec![],
            derived: Vec::new(),
        }
    );
    assert_eq!(
        preset.origin,
        PresetOrigin::LightroomXmp {
            file_name: Some("DSC_0001.xmp".into()),
            uuid: None,
            process_version: Some("15.4".into()),
            preset_type: None,
        }
    );
}

#[test]
fn a_template_reads_zstr_curves_nested_tables_and_panel_switches() {
    let preset = parse_preset(FADED, Some("Faded.lrtemplate"), &registry()).unwrap();
    assert_eq!(preset.name, "Faded Matte");
    assert_eq!(preset.group, None);
    assert_eq!(
        preset.settings,
        object(json!({
            "set-basic": {"blacks": 20, "contrast": -15, "exposure": 0.25, "temperature": 5},
            "set-curve": {
                "blue": unit(&[[0.0, 0.0], [255.0, 255.0]]),
                "luminance": unit(&[[0.0, 28.0], [64.0, 70.0], [192.0, 188.0], [255.0, 240.0]])
            },
            "set-detail": {"sharpening": 25},
            "set-grain": {"amount": 12, "roughness": 50, "size": 25},
            "set-mixer": {"black-and-white": false},
            "set-presence": {"clarity": -10},
            "set-raw": {"white-balance": "as-shot"},
            "set-vignette": {"amount": -12, "feather": 50, "midpoint": 50, "roundness": 0}
        }))
    );
    let disabled = "disabled in the preset";
    assert_eq!(
        preset.report,
        ImportReport {
            format: "lightroom-template".into(),
            process_version: Some("6.7".into()),
            mapped: vec![
                mapped("Blacks2012", "20", "set-basic", "blacks", json!(20)),
                mapped("Clarity2012", "-10", "set-presence", "clarity", json!(-10)),
                mapped("Contrast2012", "-15", "set-basic", "contrast", json!(-15)),
                mapped(
                    "ConvertToGrayscale",
                    "false",
                    "set-mixer",
                    "black-and-white",
                    json!(false),
                ),
                mapped("Exposure2012", "0.25", "set-basic", "exposure", json!(0.25)),
                mapped("GrainAmount", "12", "set-grain", "amount", json!(12)),
                mapped("GrainFrequency", "50", "set-grain", "roughness", json!(50)),
                mapped("GrainSize", "25", "set-grain", "size", json!(25)),
                mapped(
                    "IncrementalTemperature",
                    "5",
                    "set-basic",
                    "temperature",
                    json!(5)
                ),
                mapped(
                    "PostCropVignetteAmount",
                    "-12",
                    "set-vignette",
                    "amount",
                    json!(-12)
                ),
                mapped(
                    "PostCropVignetteFeather",
                    "50",
                    "set-vignette",
                    "feather",
                    json!(50)
                ),
                mapped(
                    "PostCropVignetteMidpoint",
                    "50",
                    "set-vignette",
                    "midpoint",
                    json!(50)
                ),
                mapped(
                    "PostCropVignetteRoundness",
                    "0",
                    "set-vignette",
                    "roundness",
                    json!(0)
                ),
                mapped("Sharpness", "25", "set-detail", "sharpening", json!(25)),
                // The flat interleaved array, read as its pairs.
                curve_mapped(
                    "0, 28; 64, 70; 192, 188; 255, 240",
                    &[[0.0, 28.0], [64.0, 70.0], [192.0, 188.0], [255.0, 240.0]],
                ),
                channel_mapped(
                    "ToneCurvePV2012Blue",
                    "0, 0; 255, 255",
                    "blue",
                    &[[0.0, 0.0], [255.0, 255.0]]
                ),
                // Its relative temperature is Basic's, so As shot sets only the development's.
                mapped(
                    "WhiteBalance",
                    "As Shot",
                    "set-raw",
                    "white-balance",
                    json!("as-shot")
                ),
            ],
            neutral: vec![
                neutral("AutoGrayscaleMix", "true"),
                neutral("RetouchInfo", ""),
                neutral("ToneCurveName2012", "Custom \"S\""),
            ],
            unsupported: vec![
                because("CameraProfile", "Camera [Faded]", PROFILES),
                because(
                    "Look",
                    "Amount=0.5, Name=Synthetic Chrome, Parameters=(1 fields)",
                    PROFILES
                ),
                because(
                    "PostCropVignetteStyle",
                    "2",
                    "Luxforge draws one vignette style"
                ),
            ],
            refused: vec![
                because("HueAdjustmentAqua", "10", disabled),
                because("LuminanceAdjustmentGreen", "0", disabled),
                because("SaturationAdjustmentBlue", "-30", disabled),
                because("SplitToningHighlightHue", "40", disabled),
                because("SplitToningHighlightSaturation", "18", disabled),
            ],
            derived: Vec::new(),
        }
    );
    assert_eq!(
        preset.origin,
        PresetOrigin::LightroomTemplate {
            file_name: Some("Faded.lrtemplate".into()),
            uuid: Some("8A3F5C2E-1B7D-4E90-A6C4-2D9E0F1B3A57".into()),
        }
    );
}

#[test]
fn a_template_name_and_uuid_fall_back_in_order() {
    let template = |head: &str| {
        format!(
            "s = {{ {head} type = \"Develop\", value = {{ settings = {{ Exposure2012 = 1 }}, \
             uuid = \"VALUE-UUID\" }} }}"
        )
    };
    let preset = parse_preset(&template("internalName = \"Inner\","), None, &registry()).unwrap();
    assert_eq!(preset.name, "Inner");
    assert_eq!(
        preset.origin,
        PresetOrigin::LightroomTemplate {
            file_name: None,
            uuid: Some("VALUE-UUID".into())
        }
    );
    let preset = parse_preset(
        &template("title = \"  \", internalName = \"\","),
        Some("dir/Warm.v2.lrtemplate"),
        &registry(),
    )
    .unwrap();
    assert_eq!(preset.name, "Warm.v2");
    let preset = parse_preset(&template(""), None, &registry()).unwrap();
    assert_eq!(preset.name, IMPORTED_PRESET_NAME);
    expect_error(
        parse_preset(
            "s = { type = \"Library\", value = { settings = {} } }",
            None,
            &registry(),
        ),
        ErrorKind::UnsupportedInput,
        "a Library template is not a Develop preset",
    );
    expect_error(
        parse_preset("s = { value = { settings = {} } }", None, &registry()),
        ErrorKind::UnsupportedInput,
        "the template has no Develop type",
    );
    expect_error(
        parse_preset("s = { type = \"Develop\", value = {} }", None, &registry()),
        ErrorKind::UnsupportedInput,
        "the template has no value.settings table",
    );
    expect_error(
        parse_preset(
            "s = { type = \"Develop\", value = { settings = { 1 } } }",
            None,
            &registry(),
        ),
        ErrorKind::UnsupportedInput,
        "value.settings holds an entry without a name",
    );
}

/// A template holding exactly these settings, for the rules the fixtures do not reach.
fn settings_template(settings: &str) -> String {
    format!(
        "s = {{ title = \"T\", type = \"Develop\", value = {{ settings = {{ {settings} }} }} }}"
    )
}

/// An XMP develop preset up to its open `rdf:Description`, which carries these attributes; the
/// three namespaces are the only ones declared.
fn xmp_open(attributes: &str) -> String {
    format!(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF \
         xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description \
         rdf:about=\"\" xmlns:crs=\"http://ns.adobe.com/camera-raw-settings/1.0/\" \
         crs:PresetType=\"Normal\" crs:Name=\"G\" {attributes}"
    )
}

/// An XMP develop preset holding exactly these `crs:` attributes.
fn xmp(attributes: &str) -> String {
    format!("{}/></rdf:RDF></x:xmpmeta>", xmp_open(attributes))
}

#[test]
fn a_preset_without_process_version_is_legacy_only_when_it_uses_earlier_tone_fields() {
    let legacy = inspect_preset(
        &settings_template("Exposure = 0.5, Brightness = 50, Vibrance = 10"),
        None,
        &registry(),
    )
    .unwrap();
    assert!(legacy.settings.is_empty());
    assert_eq!(legacy.report.process_version, None);
    assert_eq!(
        legacy.report.refused,
        vec![
            because(
                "Brightness",
                "50",
                "earlier-process field; Luxforge follows Process 2012"
            ),
            because(
                "Exposure",
                "0.5",
                "earlier-process field; Luxforge follows Process 2012"
            ),
            because("Vibrance", "10", "earlier process version"),
        ]
    );
    let modern = parse_preset(
        &settings_template("Exposure = 0, Exposure2012 = 0.5, Texture = 3"),
        None,
        &registry(),
    )
    .unwrap();
    assert_eq!(
        modern.settings,
        object(json!({"set-basic": {"exposure": 0.5}, "set-presence": {"texture": 3}}))
    );
    assert_eq!(modern.report.neutral, vec![neutral("Exposure", "0")]);
    let unknown = inspect_preset(
        &settings_template("ProcessVersion = \"next\", Texture = 3"),
        None,
        &registry(),
    )
    .unwrap();
    assert_eq!(
        unknown.report.refused,
        vec![because("Texture", "3", "unrecognised process version next")]
    );
}

/// Lightroom's white balance lands on each kind's own: the absolute `Temperature` and `Tint`
/// convert together onto the RAW development and are refused together; `As Shot` is the
/// development's own white balance and Basic's relative pair at 0 unless the preset carries a
/// relative value; `Custom` is neutral only when the values it names are mapped; `Auto` and named
/// modes are refused. Nothing converts between Kelvin and the relative scale.
#[test]
fn lightroom_white_balance_maps_onto_each_kinds_own_white_balance() {
    let modern = |settings: &str| {
        inspect_preset(
            &settings_template(&format!("ProcessVersion = \"15.4\", {settings}")),
            None,
            &registry(),
        )
        .unwrap()
    };
    let custom = "a custom white balance whose Temperature and Tint are refused";
    let far = modern("WhiteBalance = \"Custom\", Temperature = 50000, Tint = 150");
    assert!(far.settings.is_empty(), "{:?}", far.settings);
    let refused: Vec<(&str, &str)> = far
        .report
        .refused
        .iter()
        .map(|entry| (entry.setting.as_str(), entry.reason.as_deref().unwrap()))
        .collect();
    assert_eq!(refused.len(), 3, "{refused:?}");
    for (setting, reason) in &refused[..2] {
        assert!(["Temperature", "Tint"].contains(setting));
        assert!(reason.starts_with("out-of-range:"), "{setting}: {reason}");
        assert_eq!(reason, &refused[0].1, "the pair is refused together");
    }
    assert_eq!(refused[2], ("WhiteBalance", custom));

    let half = modern("Temperature = 5000");
    assert_eq!(
        half.report.refused,
        vec![because(
            "Temperature",
            "5000",
            "Lightroom's Temperature and Tint convert together, and the preset holds only one"
        )]
    );

    let pair = modern("WhiteBalance = \"Custom\", Temperature = 5000, Tint = 0");
    let [kelvin, tint] = crate::lightroom_to_luxforge(5000.0, 0.0).unwrap();
    assert_eq!(
        pair.settings,
        object(json!({"set-raw": {"temperature": kelvin, "tint": tint}}))
    );
    assert_eq!(pair.report.neutral, vec![neutral("WhiteBalance", "Custom")]);

    for mode in ["Auto", "Daylight", "Tungsten"] {
        let named = modern(&format!("WhiteBalance = \"{mode}\""));
        assert_eq!(
            named.report.refused,
            vec![because(
                "WhiteBalance",
                mode,
                "Luxforge has no Auto or named white balance"
            )]
        );
    }
    let bare = modern("WhiteBalance = \"Custom\"");
    assert_eq!(
        bare.report.refused,
        vec![because(
            "WhiteBalance",
            "Custom",
            "a custom white balance that names no temperature or tint"
        )]
    );

    let as_shot = modern("WhiteBalance = \"As Shot\", IncrementalTint = 4");
    assert_eq!(
        as_shot.settings,
        object(json!({"set-basic": {"tint": 4}, "set-raw": {"white-balance": "as-shot"}}))
    );
    let exposure = modern("Exposure2012 = 0.5");
    assert_eq!(
        exposure.settings,
        object(json!({"set-basic": {"exposure": 0.5}})),
        "exposure is Basic's on every kind"
    );
}

#[test]
fn panel_switches_gate_their_panels_and_unknown_switches_are_reported() {
    let preset = inspect_preset(
        &settings_template(
            "ProcessVersion = \"6.7\", EnableEffects = \"maybe\", PostCropVignetteAmount = 10, GrainAmount = 5, \
             EnableToneCurve = false, ToneCurve = { 0, 10, 255, 255 }, ParametricDarks = 20, \
             EnableFuture = false, EnableOther = true, EnableDetail = 1, Sharpness = 0, \
             EnableRetouch = \"False\", RetouchInfo = { \"spot\" }",
        ),
        None,
        &registry(),
    )
    .unwrap();
    assert_eq!(
        preset.settings,
        object(json!({"set-detail": {"sharpening": 0}}))
    );
    assert_eq!(
        preset.report,
        ImportReport {
            format: "lightroom-template".into(),
            process_version: Some("6.7".into()),
            mapped: vec![mapped(
                "Sharpness",
                "0",
                "set-detail",
                "sharpening",
                json!(0)
            )],
            neutral: vec![
                neutral("RetouchInfo", "spot"),
                neutral("ToneCurve", "0, 10; 255, 255"),
            ],
            unsupported: vec![
                because("EnableEffects", "maybe", "panel switch is not a boolean"),
                because("EnableFuture", "false", "panel switch not recognised"),
            ],
            refused: vec![
                because(
                    "GrainAmount",
                    "5",
                    "panel switch EnableEffects is not a boolean"
                ),
                because("ParametricDarks", "20", "disabled in the preset"),
                because(
                    "PostCropVignetteAmount",
                    "10",
                    "panel switch EnableEffects is not a boolean"
                ),
            ],
            derived: Vec::new(),
        }
    );
}

#[test]
fn qualifying_settings_are_neutral_only_when_the_amount_they_qualify_is() {
    let preset = inspect_preset(
        &settings_template(
            "ParametricShadowSplit = 30, ParametricShadows = 0, ParametricLights = 5, \
             PerspectiveScale = 100, UprightVersion = 151388160, PerspectiveUpright = 0, \
             GrayMixerRed = -10, VignetteMidpoint = 40, CameraProfileDigest = \"ABC\", \
             CameraProfile = \"Adobe Color\", DefringePurpleHueLo = 31, \
             ToneCurveName2012 = \"Linear\", PostCropVignetteHighlightContrast = 20, \
             PostCropVignetteAmount = 0, MaskGroupBasedCorrections = { { What = \"Mask\" } }, \
             Exposure2012 = 0",
        ),
        None,
        &registry(),
    )
    .unwrap();
    assert_eq!(
        preset.report.neutral,
        vec![
            neutral("CameraProfile", "Adobe Color"),
            neutral("CameraProfileDigest", "ABC"),
            neutral("PerspectiveScale", "100"),
            neutral("PerspectiveUpright", "0"),
            neutral("ToneCurveName2012", "Linear"),
            neutral("UprightVersion", "151388160"),
        ]
    );
    assert_eq!(
        preset.report.unsupported,
        vec![because(
            "MaskGroupBasedCorrections",
            "What=Mask",
            "Lightroom masks and local corrections are not imported"
        ),]
    );
    assert_eq!(
        preset.report.mapped,
        vec![
            mapped(
                "DefringePurpleHueLo",
                "31",
                "set-detail",
                "purple-fringe-from",
                json!(31)
            ),
            mapped("Exposure2012", "0", "set-basic", "exposure", json!(0)),
            mapped("GrayMixerRed", "-10", "set-mixer", "red-grey", json!(-10)),
            mapped(
                "ParametricLights",
                "5",
                "set-curve",
                "region-lights",
                json!(5)
            ),
            mapped(
                "ParametricShadowSplit",
                "30",
                "set-curve",
                "region-shadow-split",
                json!(30)
            ),
            mapped(
                "ParametricShadows",
                "0",
                "set-curve",
                "region-shadows",
                json!(0)
            ),
            mapped(
                "PostCropVignetteAmount",
                "0",
                "set-vignette",
                "amount",
                json!(0)
            ),
            mapped(
                "PostCropVignetteHighlightContrast",
                "20",
                "set-vignette",
                "highlights",
                json!(20)
            ),
            mapped(
                "VignetteMidpoint",
                "40",
                "set-detail",
                "vignetting-midpoint",
                json!(40)
            ),
        ]
    );
}

/// Grain transfers as the same numbers onto the grain layer, Lightroom's `GrainFrequency` onto
/// Roughness, and its seed is not carried. A `GrainAmount` of 0 is neutral and imports no grain,
/// with the settings that only qualify it, even when the Effects panel is switched off.
#[test]
fn grain_transfers_as_the_same_numbers_and_is_neutral_at_amount_zero() {
    let seed = "Luxforge's grain has one fixed pattern, a property of the output position";
    let grain = inspect_preset(
        &settings_template(
            "GrainAmount = 40, GrainSize = 60, GrainFrequency = 30, GrainSeed = 1234",
        ),
        None,
        &registry(),
    )
    .unwrap();
    assert_eq!(
        grain.settings,
        plain(json!({"set-grain": {"amount": 40, "roughness": 30, "size": 60}}))
    );
    assert_eq!(
        grain.report.mapped,
        vec![
            mapped("GrainAmount", "40", "set-grain", "amount", json!(40)),
            mapped("GrainFrequency", "30", "set-grain", "roughness", json!(30)),
            mapped("GrainSize", "60", "set-grain", "size", json!(60)),
        ]
    );
    assert_eq!(grain.report.neutral, vec![]);
    assert_eq!(
        grain.report.unsupported,
        vec![because("GrainSeed", "1234", seed)]
    );
    assert_eq!(grain.report.refused, vec![]);

    let none = inspect_preset(
        &settings_template(
            "Exposure2012 = 0.5, GrainAmount = 0, GrainSize = 60, GrainFrequency = 30, \
             GrainSeed = 1234",
        ),
        None,
        &registry(),
    )
    .unwrap();
    assert_eq!(
        none.settings,
        object(json!({"set-basic": {"exposure": 0.5}}))
    );
    assert_eq!(
        none.report.neutral,
        vec![
            neutral("GrainAmount", "0"),
            neutral("GrainFrequency", "30"),
            neutral("GrainSeed", "1234"),
            neutral("GrainSize", "60"),
        ]
    );
    assert_eq!(none.report.unsupported, vec![]);
    assert_eq!(none.report.refused, vec![]);

    let disabled = inspect_preset(
        &settings_template(
            "Exposure2012 = 0.5, EnableEffects = false, GrainAmount = 0, GrainSize = 60",
        ),
        None,
        &registry(),
    )
    .unwrap();
    assert_eq!(
        disabled.settings,
        object(json!({"set-basic": {"exposure": 0.5}}))
    );
    assert_eq!(
        disabled.report.neutral,
        vec![neutral("GrainAmount", "0"), neutral("GrainSize", "60")]
    );
    assert_eq!(disabled.report.refused, vec![]);
}

/// `ToneCurvePV2012` transfers onto `set-curve.luminance` as its points over 255, in order, and each
/// channel's onto its own curve, beside
/// the sibling settings Luxforge has no tool for: a
/// parametric region that is not zero is unsupported, and every other curve setting is neutral.
#[test]
fn a_tone_curve_transfers_as_points_on_the_unit_scale() {
    let preset = parse_preset(CURVE_XMP, Some("curve.xmp"), &registry()).unwrap();
    let points = [
        [0.0, 24.0],
        [60.0, 58.0],
        [128.0, 132.0],
        [200.0, 212.0],
        [255.0, 250.0],
    ];
    assert_eq!(preset.name, "Matte Curve");
    assert_eq!(
        preset.settings,
        object(json!({
            "set-basic": {"exposure": 0.1},
            "set-curve": {
                "blue": unit(&[[0.0, 0.0], [255.0, 255.0]]),
                "green": unit(&[[0.0, 0.0], [128.0, 120.0], [255.0, 255.0]]),
                "luminance": unit(&points),
                "red": unit(&[[0.0, 0.0], [255.0, 255.0]]),
                "region-darks": 0, "region-highlight-split": 75, "region-highlights": -10,
                "region-lights": 0, "region-midtone-split": 50, "region-shadow-split": 25,
                "region-shadows": 0
            }
        }))
    );
    assert_eq!(
        preset.settings["set-curve"]["luminance"][4],
        json!([1.0, 250.0 / 255.0]),
        "255 is the unit scale's 1"
    );
    assert_eq!(
        preset.report,
        ImportReport {
            format: "lightroom-xmp".into(),
            process_version: Some("15.4".into()),
            mapped: vec![
                mapped("Exposure2012", "+0.10", "set-basic", "exposure", json!(0.1)),
                mapped(
                    "ParametricDarks",
                    "0",
                    "set-curve",
                    "region-darks",
                    json!(0)
                ),
                mapped(
                    "ParametricHighlightSplit",
                    "75",
                    "set-curve",
                    "region-highlight-split",
                    json!(75)
                ),
                mapped(
                    "ParametricHighlights",
                    "-10",
                    "set-curve",
                    "region-highlights",
                    json!(-10)
                ),
                mapped(
                    "ParametricLights",
                    "0",
                    "set-curve",
                    "region-lights",
                    json!(0)
                ),
                mapped(
                    "ParametricMidtoneSplit",
                    "50",
                    "set-curve",
                    "region-midtone-split",
                    json!(50)
                ),
                mapped(
                    "ParametricShadowSplit",
                    "25",
                    "set-curve",
                    "region-shadow-split",
                    json!(25)
                ),
                mapped(
                    "ParametricShadows",
                    "0",
                    "set-curve",
                    "region-shadows",
                    json!(0)
                ),
                curve_mapped("0, 24; 60, 58; 128,132; 200, 212; 255, 250", &points),
                channel_mapped(
                    "ToneCurvePV2012Blue",
                    "0, 0; 255, 255",
                    "blue",
                    &[[0.0, 0.0], [255.0, 255.0]]
                ),
                channel_mapped(
                    "ToneCurvePV2012Green",
                    "0, 0; 128, 120; 255, 255",
                    "green",
                    &[[0.0, 0.0], [128.0, 120.0], [255.0, 255.0]]
                ),
                channel_mapped(
                    "ToneCurvePV2012Red",
                    "0, 0; 255, 255",
                    "red",
                    &[[0.0, 0.0], [255.0, 255.0]]
                ),
            ],
            neutral: vec![
                neutral("CurveRefineSaturation", "100"),
                neutral("ToneCurveName2012", "Custom"),
            ],
            unsupported: vec![],
            refused: vec![],
            derived: Vec::new(),
        }
    );
    assert_eq!(
        preset.origin,
        PresetOrigin::LightroomXmp {
            file_name: Some("curve.xmp".into()),
            uuid: None,
            process_version: Some("15.4".into()),
            preset_type: Some("Normal".into()),
        }
    );
    // Each part of a point is trimmed, and a flat segment is monotone.
    let trimmed = curve_template("{ \" 0 ,  0 \", \"96,128\", \"176, 128\", \"255 , 255\" }");
    assert_eq!(
        trimmed.settings["set-curve"]["luminance"],
        unit(&[[0.0, 0.0], [96.0, 128.0], [176.0, 128.0], [255.0, 255.0]])
    );
}

#[test]
fn a_tone_curve_with_seventeen_points_is_refused_with_its_count() {
    let preset = parse_preset(CURVE_17, Some("curve-17-points.xmp"), &registry()).unwrap();
    assert_eq!(
        preset.settings,
        object(json!({"set-basic": {"contrast": 8}}))
    );
    let [refused] = &preset.report.refused[..] else {
        panic!("one refusal: {:?}", preset.report.refused);
    };
    assert_eq!(refused.setting, "ToneCurvePV2012");
    assert!(
        refused.value.starts_with("0, 0; 16, 12; "),
        "{}",
        refused.value
    );
    assert!(refused.value.ends_with("; 255, 255"), "{}", refused.value);
    assert_eq!(
        refused.reason.as_deref(),
        Some("has 17 points; Luxforge's tone curve holds at most 16")
    );
    // The name is neutral beside the points it names, whatever became of them.
    assert_eq!(
        preset.report.neutral,
        vec![neutral("ToneCurveName2012", "Custom")]
    );
    assert!(preset.report.unsupported.is_empty());
    // Sixteen points are the most the curve holds, and transfer.
    let sixteen: Vec<String> = (0..16)
        .map(|index| format!("{}, {}", index * 17, index * 17))
        .collect();
    let preset = curve_template(&format!(
        "{{ {} }}",
        sixteen
            .iter()
            .map(|point| format!("\"{point}\""))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    assert_eq!(
        preset.settings["set-curve"]["luminance"]
            .as_array()
            .map(Vec::len),
        Some(16)
    );
}

#[test]
fn a_tone_curve_with_one_point_is_refused_with_its_count() {
    assert_eq!(
        curve_refusal("{ 0, 0 }"),
        "has 1 point; Luxforge's tone curve needs at least 2"
    );
    assert_eq!(
        curve_refusal("{}"),
        "has 0 points; Luxforge's tone curve needs at least 2"
    );
}

#[test]
fn a_tone_curve_item_that_is_not_a_pair_is_refused() {
    for (curve, reason) in [
        (
            "{ \"0, 0\", \"64\", \"255, 255\" }",
            "point 1 is not \"x, y\"",
        ),
        (
            "{ \"0, 0\", \"64, 56, 60\", \"255, 255\" }",
            "point 1 is not \"x, y\"",
        ),
        (
            "{ \"0, 0\", \"a, 56\", \"255, 255\" }",
            "point 1 is not \"x, y\"",
        ),
        (
            "{ \"0, 0\", \"64, \", \"255, 255\" }",
            "point 1 is not \"x, y\"",
        ),
        ("{ \"0; 0\", \"255, 255\" }", "point 0 is not \"x, y\""),
        (
            "{ \"0, 0\", { x = 64, y = 56 }, \"255, 255\" }",
            "point 1 is not \"x, y\"",
        ),
        // Every item is read before any is range-checked.
        (
            "{ \"0, 900\", \"64\", \"255, 255\" }",
            "point 1 is not \"x, y\"",
        ),
        ("\"0, 0; 255, 255\"", "not a list of \"x, y\" points"),
        ("true", "not a list of \"x, y\" points"),
    ] {
        assert_eq!(curve_refusal(curve), reason, "{curve}");
    }
}

/// A template's flat array holds its points as `x, y` pairs; an odd one does not, so it arrives as
/// bare numbers and its first number is refused as a point. The count is checked first.
#[test]
fn an_odd_flat_lrtemplate_curve_is_refused_point_by_point() {
    assert_eq!(
        curve_refusal("{ 0, 0, 128, 140, 255 }"),
        "point 0 is not \"x, y\""
    );
    assert_eq!(curve_refusal("{ 0, 0, 255 }"), "point 0 is not \"x, y\"");
    let seventeen = vec!["0"; 17].join(", ");
    assert_eq!(
        curve_refusal(&format!("{{ {seventeen} }}")),
        "has 17 points; Luxforge's tone curve holds at most 16"
    );
}

#[test]
fn a_tone_curve_value_outside_0_255_is_refused() {
    for (curve, reason) in [
        ("{ 0, 0, 128, 300, 255, 255 }", "point 1 is outside 0..255"),
        ("{ -1, 0, 255, 255 }", "point 0 is outside 0..255"),
        ("{ 0, 0, 255.5, 255 }", "point 1 is outside 0..255"),
        ("{ 0, -0.5, 255, 255 }", "point 0 is outside 0..255"),
        // Every coordinate is range-checked before any input is compared.
        ("{ 0, 0, 128, 100, 64, 300 }", "point 2 is outside 0..255"),
    ] {
        assert_eq!(curve_refusal(curve), reason, "{curve}");
    }
}

#[test]
fn a_tone_curve_whose_input_does_not_increase_is_refused() {
    for (curve, reason) in [
        (
            "{ 0, 0, 128, 100, 128, 140, 255, 255 }",
            "point 2's input does not increase",
        ),
        (
            "{ 0, 0, 200, 100, 100, 140, 255, 255 }",
            "point 2's input does not increase",
        ),
        // Every input is compared before any output: point 2's output falls, but point 3's input
        // repeats point 2's.
        (
            "{ 0, 0, 128, 140, 192, 120, 192, 200, 255, 255 }",
            "point 3's input does not increase",
        ),
    ] {
        assert_eq!(curve_refusal(curve), reason, "{curve}");
    }
}

/// Luxforge's tone curve is monotone, so an inversion is refused rather than reordered or clamped.
#[test]
fn a_decreasing_tone_curve_is_refused_as_not_monotone() {
    let preset = parse_preset(
        CURVE_DECREASING,
        Some("curve-decreasing.lrtemplate"),
        &registry(),
    )
    .unwrap();
    assert_eq!(preset.name, "Solarize");
    assert_eq!(
        preset.settings,
        object(json!({"set-basic": {"exposure": -0.2}}))
    );
    assert_eq!(
        preset.report,
        ImportReport {
            format: "lightroom-template".into(),
            process_version: Some("10.0".into()),
            mapped: vec![mapped(
                "Exposure2012",
                "-0.2",
                "set-basic",
                "exposure",
                json!(-0.2)
            )],
            neutral: vec![neutral("ToneCurveName2012", "Custom")],
            unsupported: vec![],
            refused: vec![because(
                "ToneCurvePV2012",
                "0, 0; 96, 140; 176, 110; 255, 255",
                "point 2's output decreases; Luxforge's tone curve is monotone"
            )],
            derived: Vec::new(),
        }
    );
    assert_eq!(
        preset.origin,
        PresetOrigin::LightroomTemplate {
            file_name: Some("curve-decreasing.lrtemplate".into()),
            uuid: Some("3C9E1A74-5B2D-4F80-9E16-7A0C4D2B8F13".into()),
        }
    );
    assert_eq!(
        curve_refusal("{ 0, 255, 255, 0 }"),
        "point 1's output decreases; Luxforge's tone curve is monotone"
    );
}

/// An identity curve is a curve like any other: it transfers as written and resets the Tone
/// curve, as every mapped control transfers its neutral value.
#[test]
fn an_identity_tone_curve_is_mapped() {
    let preset = curve_template("{ 0, 0, 255, 255 }");
    assert_eq!(
        preset.settings,
        object(json!({
            "set-basic": {"exposure": 0.1},
            "set-curve": {"luminance": [[0.0, 0.0], [1.0, 1.0]]}
        }))
    );
    assert_eq!(
        preset.report.mapped[1],
        mapped(
            "ToneCurvePV2012",
            "0, 0; 255, 255",
            "set-curve",
            "luminance",
            json!([[0.0, 0.0], [1.0, 1.0]])
        )
    );
    assert!(preset.report.neutral.is_empty());
    let preset = curve_template("{ 0, 0, 128, 128, 255, 255 }");
    assert_eq!(
        preset.settings["set-curve"]["luminance"],
        unit(&[[0.0, 0.0], [128.0, 128.0], [255.0, 255.0]]),
        "never decimated"
    );
}

/// A curve in a panel the preset switches off is refused as disabled, an identity curve included,
/// and never reported neutral; the other curve settings are neutral. A switch that is not a
/// boolean refuses the curve too.
#[test]
fn a_disabled_tone_curve_is_refused_as_disabled() {
    let preset = parse_preset(CURVE_DISABLED, Some("curve-disabled.xmp"), &registry()).unwrap();
    assert_eq!(preset.name, "Curve Off");
    assert_eq!(
        preset.settings,
        object(json!({"set-basic": {"exposure": 0.25}}))
    );
    assert_eq!(
        preset.report,
        ImportReport {
            format: "lightroom-xmp".into(),
            process_version: Some("15.4".into()),
            mapped: vec![mapped(
                "Exposure2012",
                "+0.25",
                "set-basic",
                "exposure",
                json!(0.25)
            )],
            neutral: vec![
                neutral("CurveRefineSaturation", "80"),
                neutral("ToneCurveName2012", "Strong Contrast"),
            ],
            unsupported: vec![],
            refused: vec![
                because("ParametricLights", "20", "disabled in the preset"),
                because(
                    "ToneCurvePV2012",
                    "0, 0; 64, 48; 192, 210; 255, 255",
                    "disabled in the preset"
                ),
                because(
                    "ToneCurvePV2012Green",
                    "0, 10; 255, 255",
                    "disabled in the preset"
                ),
            ],
            derived: Vec::new(),
        }
    );
    let identity = inspect_preset(
        &settings_template(
            "ProcessVersion = \"15.4\", EnableToneCurve = false, ToneCurvePV2012 = { 0, 0, 255, 255 }",
        ),
        None,
        &registry(),
    )
    .unwrap();
    assert!(identity.settings.is_empty());
    assert!(identity.report.neutral.is_empty());
    assert_eq!(
        identity.report.refused,
        vec![because(
            "ToneCurvePV2012",
            "0, 0; 255, 255",
            "disabled in the preset"
        )]
    );
    let unknown = inspect_preset(
        &settings_template(
            "ProcessVersion = \"15.4\", EnableToneCurve = \"maybe\", ToneCurvePV2012 = { 0, 0, 255, 255 }",
        ),
        None,
        &registry(),
    )
    .unwrap();
    assert!(unknown.settings.is_empty());
    assert_eq!(
        unknown.report.unsupported,
        vec![because(
            "EnableToneCurve",
            "maybe",
            "panel switch is not a boolean"
        )]
    );
    assert_eq!(
        unknown.report.refused,
        vec![because(
            "ToneCurvePV2012",
            "0, 0; 255, 255",
            "panel switch EnableToneCurve is not a boolean"
        )]
    );
}

/// A curve in an earlier-process preset is refused with the era, like every mapped setting there,
/// an identity curve included. Without a `ProcessVersion`, `ToneCurvePV2012` is a Process 2012
/// field, so it makes the preset modern.
#[test]
fn a_tone_curve_in_a_legacy_preset_is_refused_with_the_era() {
    let legacy = inspect_preset(
        &settings_template(
            "ProcessVersion = \"5.7\", ToneCurvePV2012 = { 0, 0, 64, 56, 255, 255 }, \
             ToneCurve = { 0, 0, 255, 255 }",
        ),
        None,
        &registry(),
    )
    .unwrap();
    assert!(legacy.settings.is_empty());
    assert!(legacy.report.neutral.is_empty());
    assert_eq!(
        legacy.report.refused,
        vec![
            because(
                "ToneCurve",
                "0, 0; 255, 255",
                "earlier-process field; Luxforge follows Process 2012"
            ),
            because(
                "ToneCurvePV2012",
                "0, 0; 64, 56; 255, 255",
                "earlier process version 5.7"
            ),
        ]
    );
    let identity = inspect_preset(
        &settings_template("ProcessVersion = \"6.6\", ToneCurvePV2012 = { 0, 0, 255, 255 }"),
        None,
        &registry(),
    )
    .unwrap();
    assert_eq!(
        identity.report.refused,
        vec![because(
            "ToneCurvePV2012",
            "0, 0; 255, 255",
            "earlier process version 6.6"
        )]
    );
    let unversioned = inspect_preset(
        &settings_template("Exposure = 0.5, ToneCurvePV2012 = { 0, 0, 64, 56, 255, 255 }"),
        None,
        &registry(),
    )
    .unwrap();
    assert_eq!(
        unversioned.settings,
        object(json!({
            "set-curve": {"luminance": unit(&[[0.0, 0.0], [64.0, 56.0], [255.0, 255.0]])}
        }))
    );
    assert_eq!(unversioned.report.neutral, vec![neutral("Exposure", "0.5")]);
}

#[test]
fn a_tone_curve_name_is_neutral_beside_its_points() {
    for (curve, mapped) in [
        ("{ 0, 0, 64, 56, 192, 200, 255, 255 }", true),
        // The points are refused, and the name still says nothing they do not.
        ("{ 0, 0, 64, 56, 192, 40, 255, 255 }", false),
    ] {
        let preset = inspect_preset(
            &settings_template(&format!(
                "ProcessVersion = \"15.4\", ToneCurveName2012 = \"Medium Contrast\", \
                 ToneCurvePV2012 = {curve}"
            )),
            None,
            &registry(),
        )
        .unwrap();
        assert_eq!(
            preset.report.neutral,
            vec![neutral("ToneCurveName2012", "Medium Contrast")],
            "{curve}"
        );
        assert!(preset.report.unsupported.is_empty(), "{curve}");
        assert_eq!(preset.report.mapped.len(), usize::from(mapped), "{curve}");
        assert_eq!(preset.report.refused.len(), usize::from(!mapped), "{curve}");
    }
}

#[test]
fn a_tone_curve_name_without_points_is_unsupported() {
    let name = |value: &str| {
        inspect_preset(
            &settings_template(&format!(
                "ProcessVersion = \"15.4\", Exposure2012 = 0.1, ToneCurveName2012 = \"{value}\""
            )),
            None,
            &registry(),
        )
        .unwrap()
        .report
    };
    for value in ["Medium Contrast", "Custom"] {
        let report = name(value);
        assert_eq!(
            report.unsupported,
            vec![because("ToneCurveName2012", value, CURVE_NAME)],
            "{value}"
        );
        assert!(report.neutral.is_empty(), "{value}");
    }
    // Linear names the identity, which is neutral with no points to carry.
    let report = name("Linear");
    assert_eq!(report.neutral, vec![neutral("ToneCurveName2012", "Linear")]);
    assert!(report.unsupported.is_empty());
}

#[test]
fn curve_refine_saturation_is_unsupported_unless_100() {
    let refine = |value: &str| {
        inspect_preset(
            &settings_template(&format!(
                "ProcessVersion = \"15.4\", Exposure2012 = 0.1, CurveRefineSaturation = {value}"
            )),
            None,
            &registry(),
        )
        .unwrap()
        .report
    };
    for (written, value) in [("100", "100"), ("100.0", "100.0"), ("\"+100\"", "+100")] {
        let report = refine(written);
        assert_eq!(
            report.neutral,
            vec![neutral("CurveRefineSaturation", value)],
            "{written}"
        );
        assert!(report.unsupported.is_empty(), "{written}");
    }
    for value in ["80", "0", "150"] {
        let report = refine(value);
        assert_eq!(
            report.unsupported,
            vec![because("CurveRefineSaturation", value, CURVE_SATURATION)],
            "{value}"
        );
        assert!(report.neutral.is_empty(), "{value}");
    }
}

#[test]
fn a_luxforge_document_maps_every_field_one_to_one_and_is_what_export_writes() {
    let preset = parse_preset(SOFT_FILM, Some("ignored.lfpreset"), &registry()).unwrap();
    let settings = plain(json!({
        "set-basic": {"contrast": 12, "exposure": 0.35, "temperature": 0, "tint": 0},
        "set-mixer": {"blue-saturation": -20},
        "set-vignette": {"amount": -18, "feather": 50, "midpoint": 50, "roundness": 0}
    }));
    assert_eq!(preset.name, "Soft film");
    assert_eq!(preset.group.as_deref(), Some("Synthetic"));
    assert_eq!(preset.settings, settings);
    assert_eq!(preset.origin, PresetOrigin::Luxforge {});
    assert_eq!(
        preset.report,
        ImportReport {
            format: "luxforge".into(),
            process_version: None,
            mapped: vec![
                mapped(
                    "set-basic.contrast",
                    "12",
                    "set-basic",
                    "contrast",
                    json!(12)
                ),
                mapped(
                    "set-basic.exposure",
                    "0.35",
                    "set-basic",
                    "exposure",
                    json!(0.35)
                ),
                mapped(
                    "set-basic.temperature",
                    "0",
                    "set-basic",
                    "temperature",
                    json!(0)
                ),
                mapped("set-basic.tint", "0", "set-basic", "tint", json!(0)),
                mapped(
                    "set-mixer.blue-saturation",
                    "-20",
                    "set-mixer",
                    "blue-saturation",
                    json!(-20)
                ),
                mapped(
                    "set-vignette.amount",
                    "-18",
                    "set-vignette",
                    "amount",
                    json!(-18)
                ),
                mapped(
                    "set-vignette.feather",
                    "50",
                    "set-vignette",
                    "feather",
                    json!(50)
                ),
                mapped(
                    "set-vignette.midpoint",
                    "50",
                    "set-vignette",
                    "midpoint",
                    json!(50)
                ),
                mapped(
                    "set-vignette.roundness",
                    "0",
                    "set-vignette",
                    "roundness",
                    json!(0)
                ),
            ],
            neutral: vec![],
            unsupported: vec![],
            refused: vec![],
            derived: Vec::new(),
        }
    );
    assert!(!preset.report.partial());
    let export = export_document("Soft film", Some("Synthetic"), &settings);
    assert_eq!(export.file_name, "Soft film.lfpreset");
    assert_eq!(export.content, SOFT_FILM);
}

#[test]
fn every_import_round_trips_through_an_exported_document() {
    for (text, file_name) in [
        (DEVELOP, "develop.xmp"),
        (OUT_OF_RANGE, "out-of-range.xmp"),
        (SIDECAR, "sidecar.xmp"),
        (FADED, "faded.lrtemplate"),
        (CURVE_XMP, "curve.xmp"),
        (CURVE_17, "curve-17-points.xmp"),
        (CURVE_DECREASING, "curve-decreasing.lrtemplate"),
        (CURVE_DISABLED, "curve-disabled.xmp"),
    ] {
        let imported = parse_preset(text, Some(file_name), &registry()).unwrap();
        let export = export_document(
            &imported.name,
            imported.group.as_deref(),
            &imported.settings,
        );
        let again = parse_preset(&export.content, Some(&export.file_name), &registry()).unwrap();
        assert_eq!(again.name, imported.name, "{file_name}");
        assert_eq!(again.group, imported.group, "{file_name}");
        assert_eq!(again.settings, imported.settings, "{file_name}");
        assert_eq!(again.origin, PresetOrigin::Luxforge {});
        let fields: usize = imported
            .settings
            .values()
            .map(|fields| fields.as_object().map_or(0, Map::len))
            .sum();
        assert_eq!(again.report.mapped.len(), fields, "{file_name}");
    }
    let export = export_document("Plain", None, &develop_settings());
    assert!(!export.content.contains("\"group\""));
    assert_eq!(
        parse_preset(&export.content, None, &registry())
            .unwrap()
            .group,
        None
    );
}

#[test]
fn export_file_names_are_safe_on_every_desktop() {
    for (name, file_name) in [
        ("Soft film", "Soft film.lfpreset"),
        ("a/b\\c:d*e?f\"g<h>i|j", "a_b_c_d_e_f_g_h_i_j.lfpreset"),
        ("tab\there", "tab_here.lfpreset"),
        ("  .hidden. ", "hidden.lfpreset"),
        ("...", "preset.lfpreset"),
        ("", "preset.lfpreset"),
        ("con", "con_.lfpreset"),
        ("COM1.backup", "COM1_.backup.lfpreset"),
        ("COM0", "COM0.lfpreset"),
        ("Console", "Console.lfpreset"),
        ("Écran 夜", "Écran 夜.lfpreset"),
    ] {
        assert_eq!(export_file_name(name), file_name, "{name:?}");
    }
    let long = "夜".repeat(128);
    let file_name = export_file_name(&long);
    assert!(file_name.len() <= MAX_STEM_BYTES + ".lfpreset".len());
    assert_eq!(file_name, format!("{}.lfpreset", "夜".repeat(66)));
}

#[test]
fn validate_settings_accepts_presettable_fields_and_refuses_everything_else() {
    let registry = registry();
    assert!(validate_settings(&registry, &develop_settings()).is_ok());
    for (settings, kind, detail) in [
        (
            json!({}),
            ErrorKind::Validation,
            "parameter settings must name 1..=16 actions",
        ),
        (
            json!({"set-teleport": {"x": 1}}),
            ErrorKind::Validation,
            "unknown action set-teleport",
        ),
        (
            json!({"Set_Basic": {"exposure": 1}}),
            ErrorKind::Validation,
            "invalid action identity Set_Basic",
        ),
        (
            json!({"transform": {"operation": "rotate-cw"}}),
            ErrorKind::Validation,
            "transform is not a field-patch action",
        ),
        (
            json!({"set-basic": {"exposure": 5.5}}),
            ErrorKind::Validation,
            "parameter exposure must be a number within -5..=5",
        ),
        (
            json!({"set-basic": {"exposure": "1"}}),
            ErrorKind::Validation,
            "parameter exposure must be a number",
        ),
        (
            json!({"set-basic": {"brightness": 10}}),
            ErrorKind::Validation,
            "unknown parameter brightness for action set-basic",
        ),
        (
            json!({"set-basic": {}}),
            ErrorKind::Validation,
            "parameter settings must give action set-basic a non-empty object of fields",
        ),
        (
            json!({"set-basic": 1}),
            ErrorKind::Validation,
            "parameter settings must give action set-basic an object of fields",
        ),
    ] {
        let error = validate_settings(&registry, &plain(settings.clone())).unwrap_err();
        assert_eq!(error.kind, kind, "{settings}: {error}");
        assert!(error.detail.contains(detail), "{settings}: {error}");
    }
    let many: Map<String, Value> = (0..17)
        .map(|index| (format!("set-a{index}"), json!({"x": 1})))
        .collect();
    let error = validate_settings(&registry, &many).unwrap_err();
    assert!(
        error
            .detail
            .contains("parameter settings must name 1..=16 actions")
    );
    let wide: Map<String, Value> = (0..65)
        .map(|index| (format!("f{index}"), json!(0)))
        .collect();
    let error = validate_settings(&registry, &plain(json!({"set-basic": wide}))).unwrap_err();
    assert!(
        error
            .detail
            .contains("parameter settings gives action set-basic more than 64 fields"),
        "{error}"
    );
}

#[test]
fn validate_settings_refuses_an_unavailable_provider() {
    let parameter = ParameterDescriptor::number("amount", 0.0, 1.0).notes("test");
    let descriptor = ModuleDescriptor {
        id: "test.away".into(),
        title: "Away".into(),
        hint: None,
        effects: vec![],
        actions: vec![ActionDescriptor {
            id: "set-away".into(),
            title: "Set away".into(),
            notes: "test".into(),
            patch: true,
            preset: true,
            analysis: None,
            shortcut: None,
            accepts_candidate: false,
            parameters: vec![parameter],
        }],
        queries: vec![],
        controls: vec![],
        reset: None,
        canvas: None,
        developer: false,
        collapsed: false,
        layout: crate::ModuleLayout::Stacked,
        availability: Availability::Unavailable {
            reason: "not installed".into(),
        },
        ..ModuleDescriptor::default()
    };
    let mut registry = ModuleRegistry::builtin();
    registry
        .register(TestModule::from_descriptor(descriptor))
        .unwrap();
    let error =
        validate_settings(&registry, &object(json!({"set-away": {"amount": 0.5}}))).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Incompatible);
    assert_eq!(error.detail, "unavailable module test.away");
}

/// A Lightroom setting whose target is not presettable in this registry is refused with the
/// registry's own refusal, the words validation, capture and apply use; the rest still maps.
#[test]
fn an_import_refuses_a_setting_whose_target_is_not_presettable_with_the_registry_wording() {
    for (disabled, reason) in [
        (true, "unavailable module luxforge.presence"),
        (false, "unknown action set-presence"),
    ] {
        let mut registry = ModuleRegistry::new();
        for module in crate::modules::linked_modules(false) {
            match module.descriptor().id.as_str() {
                "luxforge.presence" if disabled => {
                    registry.register_unavailable(module, "disabled by --disable-module")
                }
                "luxforge.presence" => continue,
                _ => registry.register(module),
            }
            .unwrap();
        }
        let preset = inspect_preset(
            &settings_template("ProcessVersion = \"11.0\", Clarity2012 = 10, Exposure2012 = 0.5"),
            None,
            &registry,
        )
        .unwrap();
        assert_eq!(
            preset.settings,
            object(json!({"set-basic": {"exposure": 0.5}})),
            "disabled: {disabled}"
        );
        assert_eq!(
            preset.report.refused,
            [because("Clarity2012", "10", reason)],
            "disabled: {disabled}"
        );
    }
}

#[test]
fn a_luxforge_document_is_strict_about_its_shape_and_version() {
    let document = |body: &str| format!("{{\"format\": \"luxforge.preset\", {body}}}");
    let settings = "\"settings\": {\"set-basic\": {\"exposure\": 1}}";
    for (text, kind, detail) in [
        (
            document(&format!("\"version\": 2, \"name\": \"n\", {settings}")),
            ErrorKind::UnsupportedInput,
            "Luxforge preset document version 2 is not supported; this build reads version 1",
        ),
        (
            document(&format!("\"version\": \"1\", \"name\": \"n\", {settings}")),
            ErrorKind::UnsupportedInput,
            "Luxforge preset document version \"1\" is not supported",
        ),
        (
            document(&format!("\"name\": \"n\", {settings}")),
            ErrorKind::UnsupportedInput,
            "has no version",
        ),
        (
            document(&format!(
                "\"version\": 1, \"name\": \"n\", \"extra\": 1, {settings}"
            )),
            ErrorKind::UnsupportedInput,
            "unknown field `extra`",
        ),
        (
            document("\"version\": 1, \"name\": \"n\""),
            ErrorKind::UnsupportedInput,
            "missing field `settings`",
        ),
        (
            document("\"version\": 1, \"name\": \"n\", \"settings\": {\"transform\": {\"x\": 1}}"),
            ErrorKind::Validation,
            "transform is not a field-patch action",
        ),
        (
            document("\"version\": 1, \"name\": \"n\", \"settings\": {}"),
            ErrorKind::Validation,
            "parameter settings must name 1..=16 actions",
        ),
        (
            "{\"format\": \"lightroom.preset\", \"version\": 1}".to_owned(),
            ErrorKind::UnsupportedInput,
            "not a Luxforge, Lightroom XMP or .lrtemplate preset",
        ),
        (
            "{\"settings\": {}}".to_owned(),
            ErrorKind::UnsupportedInput,
            "not a Luxforge, Lightroom XMP or .lrtemplate preset",
        ),
        (
            "{\"format\": ".to_owned(),
            ErrorKind::UnsupportedInput,
            "malformed JSON",
        ),
        (
            format!("{}{}", "{\"a\":".repeat(200), "1"),
            ErrorKind::ResourceLimit,
            "deeper than 128 levels",
        ),
    ] {
        expect_error(parse_preset(&text, None, &registry()), kind, detail);
    }
    let blank = document(&format!("\"version\": 1, \"name\": \"  \", {settings}"));
    let preset = parse_preset(&blank, Some("Named.lfpreset"), &registry()).unwrap();
    assert_eq!(preset.name, "Named");
}

#[test]
fn malformed_oversized_and_over_deep_input_fails_with_a_structured_error() {
    let registry = registry();
    let truncated = &DEVELOP[..DEVELOP.len() / 2];
    let dtd = format!(
        "<?xml version=\"1.0\"?><!DOCTYPE x:xmpmeta [<!ENTITY e \"x\">]>{}",
        &DEVELOP
    );
    let deep_xml = format!(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">{}{}</x:xmpmeta>",
        "<a>".repeat(MAX_XMP_DEPTH),
        "</a>".repeat(MAX_XMP_DEPTH)
    );
    let many_nodes = format!(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">{}</x:xmpmeta>",
        "<a/>".repeat(MAX_XMP_NODES as usize)
    );
    let deep_lua = format!(
        "s = {}{}",
        "{ a = ".repeat(MAX_TEMPLATE_DEPTH) + "{",
        "}".repeat(MAX_TEMPLATE_DEPTH + 1)
    );
    let many_values = format!("s = {{ {} }}", "0,".repeat(MAX_TEMPLATE_VALUES));
    let oversized = format!("{}{}", SOFT_FILM, " ".repeat(MAX_PRESET_BYTES));
    let no_camera_raw = "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF \
                         xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
                         <rdf:Description xmlns:tiff=\"http://ns.adobe.com/tiff/1.0/\" \
                         tiff:Make=\"X\"/></rdf:RDF></x:xmpmeta>";
    let neutral_only = settings_template("PerspectiveScale = 100, GrainAmount = 0");
    let cases: Vec<(String, ErrorKind, &str)> = vec![
        (
            truncated.into(),
            ErrorKind::UnsupportedInput,
            "malformed XMP",
        ),
        (dtd, ErrorKind::UnsupportedInput, "may not contain a DTD"),
        (deep_xml, ErrorKind::ResourceLimit, "deeper than 64 levels"),
        (
            many_nodes,
            ErrorKind::ResourceLimit,
            "more than 200000 XML nodes",
        ),
        (
            "<html><body/></html>".into(),
            ErrorKind::UnsupportedInput,
            "not a Luxforge, Lightroom XMP or .lrtemplate preset",
        ),
        (
            no_camera_raw.into(),
            ErrorKind::UnsupportedInput,
            "no Camera Raw settings",
        ),
        (
            "s = { title = @ }".into(),
            ErrorKind::UnsupportedInput,
            "unsupported value at byte 14",
        ),
        (
            "\u{feff}\n s = { title = \"open }".into(),
            ErrorKind::UnsupportedInput,
            "unterminated string at byte 19",
        ),
        (deep_lua, ErrorKind::ResourceLimit, "deeper than 16 levels"),
        (
            many_values,
            ErrorKind::ResourceLimit,
            "more than 100000 values",
        ),
        (oversized, ErrorKind::ResourceLimit, "at most 1048576 bytes"),
        (
            "".into(),
            ErrorKind::UnsupportedInput,
            "not a Luxforge, Lightroom XMP or .lrtemplate preset",
        ),
        (
            "settings = {}".into(),
            ErrorKind::UnsupportedInput,
            "not a Luxforge, Lightroom XMP or .lrtemplate preset",
        ),
        (
            neutral_only,
            ErrorKind::UnsupportedInput,
            "no setting Luxforge can apply (0 mapped, 2 neutral, 0 unsupported, 0 refused)",
        ),
    ];
    for (text, kind, detail) in cases {
        expect_error(parse_preset(&text, None, &registry), kind, detail);
    }
    // A document exactly at the limit is read, not refused for its size.
    let padded = format!(
        "{SOFT_FILM}{}",
        " ".repeat(MAX_PRESET_BYTES - SOFT_FILM.len())
    );
    assert!(parse_preset(&padded, None, &registry).is_ok());
}

#[test]
fn origins_and_reports_serialize_to_the_record_shapes() {
    let origin = PresetOrigin::LightroomXmp {
        file_name: Some("a.xmp".into()),
        uuid: None,
        process_version: Some("11.0".into()),
        preset_type: None,
    };
    let value = serde_json::to_value(&origin).unwrap();
    assert_eq!(
        value,
        json!({"kind": "lightroom-xmp", "file_name": "a.xmp", "process_version": "11.0"})
    );
    assert_eq!(
        serde_json::from_value::<PresetOrigin>(value).unwrap(),
        origin
    );
    assert_eq!(
        serde_json::to_value(PresetOrigin::Luxforge {}).unwrap(),
        json!({"kind": "luxforge"})
    );
    assert_eq!(
        serde_json::to_value(PresetOrigin::LightroomTemplate {
            file_name: None,
            uuid: Some("u".into())
        })
        .unwrap(),
        json!({"kind": "lightroom-template", "uuid": "u"})
    );
    assert!(
        serde_json::from_value::<PresetOrigin>(json!({"kind": "luxforge", "extra": 1})).is_err()
    );
    assert!(serde_json::from_value::<PresetOrigin>(json!({"kind": "dng"})).is_err());
    assert!(
        serde_json::from_value::<PresetOrigin>(json!({"kind": "lightroom-xmp", "extra": 1}))
            .is_err()
    );
    let report = parse_preset(OUT_OF_RANGE, None, &registry())
        .unwrap()
        .report;
    let value = serde_json::to_value(&report).unwrap();
    assert_eq!(value["format"], "lightroom-xmp");
    assert_eq!(value["process_version"], "15.4");
    assert_eq!(
        value["mapped"][1],
        json!({"setting": "IncrementalTemperature", "value": "+15", "action": "set-basic",
               "field": "temperature", "applied": 15})
    );
    assert_eq!(
        value["refused"][3],
        json!({"setting": "Vibrance", "value": "lots", "reason": "not a number"})
    );
    assert_eq!(
        serde_json::from_value::<ImportReport>(value).unwrap(),
        report
    );
    let neutral_entry = serde_json::to_value(neutral("GrainAmount", "0")).unwrap();
    assert_eq!(
        neutral_entry,
        json!({"setting": "GrainAmount", "value": "0"})
    );
    assert_eq!(
        serde_json::to_value(report.counts()).unwrap(),
        json!({"mapped": 6, "neutral": 1, "unsupported": 0, "refused": 4})
    );
}

/// The worst-case parse time for a document at the request limit, printed rather than asserted:
/// timing gates do not belong in the test suite. Each shape presses one bound: attributes on one
/// element, namespaces in scope, nested structures, template entries and template values.
///
/// ```text
/// cargo test --release --package luxforge-core --lib measure_preset_parse -- --ignored --nocapture
/// ```
#[test]
#[ignore = "a measurement, not a gate"]
fn measure_preset_parse_at_the_size_limit() {
    let registry = registry();
    let fill = |head: &str, tail: &str, entry: &dyn Fn(usize) -> String| {
        let mut text = head.to_owned();
        let mut index = 0;
        loop {
            let next = entry(index);
            if text.len() + next.len() + tail.len() > MAX_PRESET_BYTES {
                break;
            }
            text.push_str(&next);
            index += 1;
        }
        text.push_str(tail);
        (text, index)
    };
    const SETTINGS: &str = "crs:ProcessVersion=\"15.4\" crs:Exposure2012=\"+0.35\"";
    let description = |attributes: usize| {
        let mut text = xmp_open(SETTINGS);
        for index in 0..attributes {
            text.push_str(&format!(" crs:S{index}=\"+{index}.5\""));
        }
        text
    };
    let close = "</rdf:Description></rdf:RDF></x:xmpmeta>";
    let point = |index: usize| format!("<rdf:li>{}, {}</rdf:li>", index % 256, (index + 1) % 256);
    let mut spare = String::new();
    for index in 0..MAX_XMP_NAMESPACES - 3 {
        spare.push_str(&format!(" xmlns:n{index}=\"urn:n{index}\""));
    }
    let shapes = [
        // Every attribute on one element: the prescan refuses it before the parser's quadratic
        // duplicate check runs.
        (
            "XMP, unbounded attributes on one element",
            fill(&description(0), "/></rdf:RDF></x:xmpmeta>", &|index| {
                format!(" crs:S{index}=\"+{index}.5\"")
            }),
        ),
        // One element at the attribute-pair budget, 1,999 attributes with its namespace
        // declaration, and the rest of the file one curve.
        (
            "XMP, 1,999 attributes on one element and a curve",
            fill(
                &format!("{}><crs:ToneCurvePV2012><rdf:Seq>", description(1993)),
                &format!("</rdf:Seq></crs:ToneCurvePV2012>{close}"),
                &point,
            ),
        ),
        // Just under the node limit, then padding to the size limit.
        (
            "XMP, 199,000 empty elements",
            fill(
                &format!("{}><crs:ToneCurvePV2012><rdf:Seq>", description(0)),
                &format!("</rdf:Seq></crs:ToneCurvePV2012>{close}"),
                &|index| {
                    if index < 199_000 {
                        "<i/>".to_owned()
                    } else {
                        " ".repeat(64)
                    }
                },
            ),
        ),
        // Every element resolves its prefix past the most namespace declarations allowed.
        (
            "XMP, 128 namespaces in scope and a curve",
            fill(
                // The spare declarations sit on the outermost element, ahead of the ones the
                // elements resolve.
                &format!(
                    "{}><crs:ToneCurvePV2012><rdf:Seq>",
                    xmp_open(SETTINGS).replacen(
                        "adobe:ns:meta/\"",
                        &format!("adobe:ns:meta/\"{spare}"),
                        1
                    )
                ),
                &format!("</rdf:Seq></crs:ToneCurvePV2012>{close}"),
                &point,
            ),
        ),
        // A heavily retouched sidecar: many nested structures of 40 fields each.
        (
            "XMP, nested structures of 40 fields",
            fill(
                &format!("{}><crs:RetouchAreas><rdf:Seq>", description(0)),
                &format!("</rdf:Seq></crs:RetouchAreas>{close}"),
                &|index| {
                    let mut item = "<rdf:li><rdf:Description".to_owned();
                    for field in 0..40 {
                        item.push_str(&format!(" crs:F{field}=\"{index}\""));
                    }
                    item + "/></rdf:li>"
                },
            ),
        ),
        (
            "template, unrecognised settings",
            fill(
                "s = { title = \"Big\", type = \"Develop\", value = { settings = { \
                 ProcessVersion = \"6.7\", Exposure2012 = 0.35, ",
                "}, }, }",
                &|index| format!("S{index} = {index}.5, "),
            ),
        ),
        // A flat curve just inside the value limit, padded with spaces to the size limit.
        (
            "template, one flat curve at the value limit",
            fill(
                "s = { title = \"Big\", type = \"Develop\", value = { settings = { \
                 ProcessVersion = \"6.7\", Exposure2012 = 0.35, ToneCurvePV2012 = { ",
                "}, }, }, }",
                &|index| {
                    if index < MAX_TEMPLATE_VALUES - 16 {
                        format!("{}, ", index % 256)
                    } else {
                        " ".repeat(64)
                    }
                },
            ),
        ),
    ];
    for (label, (text, count)) in shapes {
        let preset = inspect_preset(&text, None, &registry);
        let outcome = match &preset {
            Ok(preset) => format!("{}", preset.report.counts()),
            Err(error) => format!("{error}"),
        };
        let mut samples = Vec::new();
        for _ in 0..20 {
            let start = Instant::now();
            let _ =
                std::hint::black_box(inspect_preset(std::hint::black_box(&text), None, &registry));
            samples.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        let ms = luxforge_testbase::Distribution::of(samples).expect("runs ran");
        println!(
            "{label}: {} bytes, {count} entries; p50 {:.2} ms, max {:.2} ms over 20 runs; {outcome}",
            text.len(),
            ms.p50,
            ms.max,
        );
    }
}

// -------------------------------------------------------------------------------------------
// Split toning and colour grading
// -------------------------------------------------------------------------------------------

const COLOR_GRADE: &str = include_str!("../../../../fixtures/presets/color-grade.xmp");
const COLOR_GRADE_PARTIAL: &str =
    include_str!("../../../../fixtures/presets/color-grade-partial.xmp");
const SPLIT_TONING: &str = include_str!("../../../../fixtures/presets/split-toning.xmp");
const SPLIT_TONING_UNVERSIONED: &str =
    include_str!("../../../../fixtures/presets/split-toning-unversioned.xmp");
const SPLIT_TONING_TEMPLATE: &str =
    include_str!("../../../../fixtures/presets/split-toning.lrtemplate");

/// The mixer fields a settings set holds.
fn mixer_fields(preset: &ImportedPreset) -> Map<String, Value> {
    preset
        .settings
        .get("set-mixer")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

/// What a legacy split-toning document adds beside its own values.
fn legacy_split_toning() -> Map<String, Value> {
    object(json!({
        "grade-blending": 100.0, "grade-shadows-luminance": 0.0, "grade-midtones-hue": 0.0,
        "grade-midtones-saturation": 0.0, "grade-midtones-luminance": 0.0,
        "grade-highlights-luminance": 0.0, "grade-global-hue": 0.0,
        "grade-global-saturation": 0.0, "grade-global-luminance": 0.0
    }))
}

/// The one derived entry a split-toning document reports, refused for this reason or written.
fn split_toning_derived(refused: Option<&str>) -> Vec<DerivedSettings> {
    vec![DerivedSettings {
        reason: "split toning written before Color Grading: Blending 100 and every control \
                 Color Grading added at 0"
            .into(),
        settings: object(json!({"set-mixer": legacy_split_toning()})),
        refused: refused.map(str::to_owned),
    }]
}

/// A Camera Raw 13.2 document is Color Grading: every grading setting transfers onto its own
/// field as written, Blending and the 360° seam included, beside HSL, and nothing more is added.
/// Each setting's value is distinct, so the fields prove the mapping.
#[test]
fn a_color_grading_document_transfers_every_grading_setting() {
    let preset = parse_preset(COLOR_GRADE, Some("color-grade.xmp"), &registry()).unwrap();
    assert_eq!(
        mixer_fields(&preset),
        mixer_object(json!({
            "orange-hue": -6,
            "grade-shadows-hue": 195, "grade-shadows-saturation": 28,
            "grade-highlights-hue": 42, "grade-highlights-saturation": 35,
            "grade-balance": -15,
            "grade-midtones-hue": 30, "grade-midtones-saturation": 8,
            "grade-shadows-luminance": -10, "grade-midtones-luminance": 0,
            "grade-highlights-luminance": 5,
            "grade-global-hue": 360, "grade-global-saturation": 4,
            "grade-global-luminance": -3, "grade-blending": 65
        }))
    );
    assert_eq!(preset.report.mapped.len(), 15);
    assert!(
        preset.report.refused.is_empty(),
        "{:?}",
        preset.report.refused
    );
    assert!(preset.report.unsupported.is_empty());
    assert!(preset.report.derived.is_empty());
}

/// A sparse Color Grading document is a patch of exactly the fields it holds: luminance without a
/// saturation, a midtone tint, and nothing about Blending or the other wheels, which keep the
/// photo's own values when it is applied.
#[test]
fn a_partial_color_grading_document_is_a_patch_of_its_own_fields() {
    let preset = parse_preset(COLOR_GRADE_PARTIAL, None, &registry()).unwrap();
    assert_eq!(
        preset.settings,
        object(json!({"set-mixer": {
            "grade-midtones-hue": 38, "grade-midtones-saturation": 12,
            "grade-shadows-luminance": 15
        }}))
    );
    assert_eq!(preset.report.mapped.len(), 3);
}

/// A document written before Color Grading (Camera Raw 12.4, or any `.lrtemplate`) is split
/// toning: its Shadows, Highlights and Balance transfer, Blending becomes 100 and every control
/// Color Grading added is written neutral, so applying it replaces any earlier grade; HSL is kept
/// as its own fields. The added values are one derived entry, not a setting of the file, so each
/// setting is mapped once and counted once.
#[test]
fn a_legacy_split_toning_document_becomes_full_blending_split_toning() {
    let preset = parse_preset(SPLIT_TONING, None, &registry()).unwrap();
    let mut expected = mixer_object(json!({
        "blue-saturation": -10, "grade-shadows-hue": 220, "grade-shadows-saturation": 25,
        "grade-highlights-hue": 50, "grade-highlights-saturation": 30, "grade-balance": 20
    }));
    expected.extend(legacy_split_toning());
    assert_eq!(mixer_fields(&preset), expected);
    let mixer =
        |setting, value, field, applied| mapped(setting, value, "set-mixer", field, applied);
    assert_eq!(
        preset.report.mapped,
        [
            mixer(
                "SaturationAdjustmentBlue",
                "-10",
                "blue-saturation",
                json!(-10)
            ),
            mixer("SplitToningBalance", "+20", "grade-balance", json!(20)),
            mixer(
                "SplitToningHighlightHue",
                "50",
                "grade-highlights-hue",
                json!(50)
            ),
            mixer(
                "SplitToningHighlightSaturation",
                "30",
                "grade-highlights-saturation",
                json!(30)
            ),
            mixer(
                "SplitToningShadowHue",
                "220",
                "grade-shadows-hue",
                json!(220)
            ),
            mixer(
                "SplitToningShadowSaturation",
                "25",
                "grade-shadows-saturation",
                json!(25)
            ),
        ]
    );
    assert_eq!(preset.report.derived, split_toning_derived(None));
    assert!(preset.report.refused.is_empty());
    assert!(!preset.report.partial());
    assert_eq!(
        preset.report.counts().to_string(),
        "6 mapped, 0 neutral, 0 unsupported, 0 refused"
    );

    let template = parse_preset(SPLIT_TONING_TEMPLATE, None, &registry()).unwrap();
    let mut expected = mixer_object(json!({
        "red-hue": 5, "grade-shadows-hue": 210, "grade-shadows-saturation": 18,
        "grade-highlights-hue": 55, "grade-highlights-saturation": 22, "grade-balance": -30
    }));
    expected.extend(legacy_split_toning());
    assert_eq!(mixer_fields(&template), expected);
    assert_eq!(template.report.mapped.len(), 6);
    assert_eq!(template.report.derived, split_toning_derived(None));
    assert_eq!(template.name, "Cross Split");
}

/// Camera Raw writes point releases into `Version`: 12.4.1 is before Color Grading, so its split
/// toning gains the fill, and 13.0.1 is Color Grading, a patch of exactly what it holds.
#[test]
fn a_point_release_camera_raw_version_decides_the_grading_model() {
    let split = "crs:ProcessVersion=\"11.0\" crs:SplitToningShadowHue=\"200\" \
                 crs:SplitToningShadowSaturation=\"20\"";
    let early = parse_preset(
        &xmp(&format!("crs:Version=\"12.4.1\" {split}")),
        None,
        &registry(),
    )
    .unwrap();
    let mut expected = object(json!({"grade-shadows-hue": 200, "grade-shadows-saturation": 20}));
    expected.extend(legacy_split_toning());
    assert_eq!(mixer_fields(&early), expected);
    assert_eq!(early.report.mapped.len(), 2);
    assert_eq!(early.report.derived, split_toning_derived(None));
    assert!(early.report.refused.is_empty());

    let later = parse_preset(
        &xmp(&format!("crs:Version=\"13.0.1\" {split}")),
        None,
        &registry(),
    )
    .unwrap();
    assert_eq!(
        later.settings,
        object(json!({"set-mixer": {"grade-shadows-hue": 200, "grade-shadows-saturation": 20}}))
    );
    assert!(later.report.derived.is_empty());
    assert!(later.report.refused.is_empty());
}

/// A split-toning document with a grading setting refused does not write the fill: Blending 100
/// and the zeroed controls would replace the photo's grade without the tint meant to replace it.
/// What does transfer still transfers, and the fill is reported with the reason it was left out.
#[test]
fn a_refused_split_toning_setting_leaves_the_fill_out() {
    let preset = inspect_preset(
        &xmp(
            "crs:Version=\"12.4\" crs:ProcessVersion=\"11.0\" crs:SplitToningShadowHue=\"400\" \
              crs:SplitToningShadowSaturation=\"20\" crs:SplitToningBalance=\"+20\"",
        ),
        None,
        &registry(),
    )
    .unwrap();
    assert_eq!(
        preset.settings,
        object(json!({"set-mixer": {"grade-shadows-saturation": 20, "grade-balance": 20}}))
    );
    assert_eq!(
        preset.report.refused,
        vec![because(
            "SplitToningShadowHue",
            "400",
            "outside Luxforge's range 0..360"
        )]
    );
    assert_eq!(
        preset.report.derived,
        split_toning_derived(Some(
            "a split-toning setting is refused, so the document's split toning is not reproduced"
        ))
    );
    assert!(preset.report.partial());
}

/// Where the document does not show which model it was written for, its grading settings are
/// refused with the reason and nothing is guessed: split toning without a Camera Raw version, Color
/// Grading settings in a `.lrtemplate` or in a document whose version predates Color Grading. The
/// other settings still import.
#[test]
fn an_ambiguous_grading_document_is_refused_rather_than_guessed() {
    let unversioned = inspect_preset(SPLIT_TONING_UNVERSIONED, None, &registry()).unwrap();
    assert_eq!(
        unversioned.settings,
        object(json!({"set-basic": {"vibrance": 8}}))
    );
    let reason = "no Camera Raw version, so split toning cannot be told from Color Grading";
    assert_eq!(
        unversioned.report.refused,
        vec![
            because("SplitToningShadowHue", "200", reason),
            because("SplitToningShadowSaturation", "20", reason),
        ]
    );

    let template = inspect_preset(
        &settings_template(
            "ProcessVersion = \"6.7\", Exposure2012 = 0.2, ColorGradeMidtoneHue = 30, \
             SplitToningShadowSaturation = 10",
        ),
        None,
        &registry(),
    )
    .unwrap();
    assert_eq!(
        template.settings,
        object(json!({"set-basic": {"exposure": 0.2}}))
    );
    let reason = "Color Grading settings in a .lrtemplate preset, which Lightroom wrote only \
                  before Color Grading existed";
    assert_eq!(
        template.report.refused,
        vec![
            because("ColorGradeMidtoneHue", "30", reason),
            because("SplitToningShadowSaturation", "10", reason),
        ]
    );

    let early = inspect_preset(
        &xmp("crs:Version=\"12.4\" crs:ProcessVersion=\"11.0\" crs:ColorGradeGlobalSat=\"10\""),
        None,
        &registry(),
    )
    .unwrap();
    assert!(early.settings.is_empty());
    assert_eq!(
        early.report.refused,
        vec![because(
            "ColorGradeGlobalSat",
            "10",
            "Color Grading settings in a document written by Camera Raw 12.4, before Color \
             Grading existed"
        )]
    );

    // Without a version, a Color Grading setting is itself the evidence.
    let modern = inspect_preset(
        &xmp(
            "crs:ProcessVersion=\"11.0\" crs:ColorGradeGlobalSat=\"10\" \
              crs:SplitToningShadowHue=\"200\"",
        ),
        None,
        &registry(),
    )
    .unwrap();
    assert_eq!(
        mixer_fields(&modern),
        object(json!({"grade-global-saturation": 10, "grade-shadows-hue": 200}))
    );
}

/// Values outside a grading field's range, or not numbers, are refused and never clamped; a
/// switched-off split-toning panel refuses every grading setting as disabled.
#[test]
fn grading_values_are_refused_out_of_range_and_when_the_panel_is_off() {
    let preset = inspect_preset(
        &xmp(
            "crs:Version=\"15.4\" crs:ProcessVersion=\"11.0\" crs:ColorGradeBlending=\"120\" \
              crs:SplitToningShadowHue=\"361\" crs:ColorGradeGlobalSat=\"-1\" \
              crs:ColorGradeMidtoneLum=\"bright\" crs:ColorGradeShadowLum=\"-100\"",
        ),
        None,
        &registry(),
    )
    .unwrap();
    assert_eq!(
        preset.settings,
        object(json!({"set-mixer": {"grade-shadows-luminance": -100}}))
    );
    assert_eq!(
        preset.report.refused,
        vec![
            because(
                "ColorGradeBlending",
                "120",
                "outside Luxforge's range 0..100"
            ),
            because(
                "ColorGradeGlobalSat",
                "-1",
                "outside Luxforge's range 0..100"
            ),
            because("ColorGradeMidtoneLum", "bright", "not a number"),
            because(
                "SplitToningShadowHue",
                "361",
                "outside Luxforge's range 0..360"
            ),
        ]
    );

    let off = inspect_preset(
        &xmp(
            "crs:Version=\"15.4\" crs:ProcessVersion=\"11.0\" crs:EnableSplitToning=\"False\" \
              crs:ColorGradeMidtoneSat=\"20\" crs:Vibrance=\"5\"",
        ),
        None,
        &registry(),
    )
    .unwrap();
    assert_eq!(off.settings, object(json!({"set-basic": {"vibrance": 5}})));
    assert_eq!(
        off.report.refused,
        vec![because(
            "ColorGradeMidtoneSat",
            "20",
            "disabled in the preset"
        )]
    );
}

#[test]
fn auto_tone_import_maps_analysis_and_reports_the_overridden_eight_fields() {
    let keys = [
        "Exposure2012",
        "Contrast2012",
        "Highlights2012",
        "Shadows2012",
        "Whites2012",
        "Blacks2012",
        "Vibrance",
        "Saturation",
    ];
    let fields = keys.map(|key| format!("{key} = 12")).join(", ");
    let template = settings_template(&format!(
        "ProcessVersion = \"15.4\", AutoTone = true, IncrementalTemperature = 7, {fields}"
    ));
    let xmp_fields = keys.map(|key| format!("crs:{key}=\"12\"")).join(" ");
    let xmp = xmp(&format!(
        "crs:ProcessVersion=\"15.4\" crs:AutoTone=\"True\" crs:IncrementalTemperature=\"7\" \
         {xmp_fields}"
    ));
    for content in [&template, &xmp] {
        let preset = parse_preset(content, None, &registry()).unwrap();
        assert_eq!(
            preset.settings,
            object(json!({"auto-tone":{},"set-basic":{"temperature":7}}))
        );
        assert_eq!(preset.report.mapped.len(), 2);
        assert_eq!(preset.report.neutral.len(), 8);
        assert!(preset.report.neutral.iter().all(|row| {
            row.reason
                .as_deref()
                .unwrap()
                .contains("overridden by Auto tone")
        }));
        let analysis = preset
            .report
            .mapped
            .iter()
            .find(|row| row.setting == "AutoTone")
            .unwrap();
        assert_eq!(analysis.field, None);
        assert_eq!(analysis.applied, json!({}));
        assert!(preset.report.refused.is_empty());
    }
    let disabled = inspect_preset(
        &settings_template("ProcessVersion = \"15.4\", AutoTone = false, Exposure2012 = 1"),
        None,
        &registry(),
    )
    .unwrap();
    assert_eq!(
        disabled.settings,
        object(json!({"set-basic":{"exposure":1}}))
    );
    assert_eq!(disabled.report.neutral[0].setting, "AutoTone");
    let own =
        json!({"format":"luxforge.preset","version":1,"name":"Auto","settings":{"auto-tone":{}}})
            .to_string();
    assert_eq!(
        parse_preset(&own, None, &registry()).unwrap().settings,
        object(json!({"auto-tone":{}}))
    );
}

#[test]
fn removing_chromatic_aberration_imports_as_the_per_photo_measurement() {
    let read = |on: &str| {
        let content = xmp(&format!(
            "crs:ProcessVersion=\"15.4\" crs:AutoLateralCA=\"{on}\" crs:Contrast2012=\"5\""
        ));
        parse_preset(&content, None, &registry()).unwrap()
    };
    let on = read("1");
    assert_eq!(
        on.settings,
        object(json!({"auto-colour-fringes":{},"set-basic":{"contrast":5}}))
    );
    assert!(on.report.refused.is_empty());
    let off = read("0");
    assert_eq!(off.settings, object(json!({"set-basic":{"contrast":5}})));
    assert_eq!(off.report.neutral[0].setting, "AutoLateralCA");
}

/// A black-and-white preset carries its conversion, its mix and its toning; Lightroom's default
/// monochrome profile is neutral beside them.
#[test]
fn a_black_and_white_preset_carries_the_conversion_and_the_mix() {
    let preset = parse_preset(
        &settings_template(
            "ConvertToGrayscale = true, GrayMixerRed = 30, \
             GrayMixerBlue = -55, CameraProfile = \"Adobe Monochrome\"",
        ),
        None,
        &registry(),
    )
    .unwrap();
    assert_eq!(
        preset.settings,
        object(json!({
            "set-mixer": {"black-and-white": true, "blue-grey": -55, "red-grey": 30}
        }))
    );
    assert_eq!(
        preset.report.neutral,
        vec![neutral("CameraProfile", "Adobe Monochrome")]
    );
    assert!(preset.report.unsupported.is_empty());
}

/// An automatic mix is found again for each photo, so the mix the preset was saved with is not
/// imported; in a colour preset it does nothing.
#[test]
fn an_automatic_black_and_white_mix_imports_as_the_per_photo_analysis() {
    let read = |converted: bool| {
        let template = settings_template(&format!(
            "ConvertToGrayscale = {converted}, AutoGrayscaleMix = true, GrayMixerRed = 30, \
             Contrast2012 = 5, ProcessVersion = \"15.4\""
        ));
        parse_preset(&template, None, &registry()).unwrap()
    };
    let preset = read(true);
    assert_eq!(
        preset.settings,
        object(json!({"auto-black-and-white":{},"set-basic":{"contrast":5}}))
    );
    let reason = "overridden by the automatic mix, recomputed for each photo";
    for setting in ["ConvertToGrayscale", "GrayMixerRed"] {
        let row = preset
            .report
            .neutral
            .iter()
            .find(|row| row.setting == setting)
            .unwrap();
        assert_eq!(row.reason.as_deref(), Some(reason));
    }
    assert!(
        read(false)
            .report
            .neutral
            .iter()
            .any(|row| row.setting == "AutoGrayscaleMix")
    );
}
