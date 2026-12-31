//! Figma REST (`GET /v1/files/:key`) JSON -> [`Document`].
//!
//! The `.fig` importer converts its kiwi message into this same JSON shape and
//! reuses this mapper, so every field name below is the REST name.

use crate::effect_units;
use crate::svgpath::parse_path;
use crate::FigError;
use designos_doc::*;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

const MAX_DEPTH: usize = 300;

// ------------------------------------------------------------ JSON helpers

pub(crate) fn num(v: &Value) -> Option<f32> {
    v.as_f64().map(|x| x as f32)
}
pub(crate) fn fnum(v: &Value, k: &str) -> Option<f32> {
    v.get(k).and_then(num)
}
/// Largest instance scale factor the importer applies: well past anything the scale tool makes, small enough
/// that a scaled position or size stays finite.
const MAX_UNIFORM_SCALE: f32 = 1.0e4;
/// Whether an instance's `uniformScaleFactor` is one to apply: finite, positive, at most [`MAX_UNIFORM_SCALE`],
/// and not 1. A file is not trusted: an infinite factor would turn every zero coordinate into NaN.
fn is_uniform_scale(s: f32) -> bool {
    s.is_finite() && s > 0.0 && s <= MAX_UNIFORM_SCALE && (s - 1.0).abs() > 1e-4
}
/// Per-page deferred instances, pages already hydrated, instance targets and expanded instances.
type DeferredHydration = (HashMap<NodeId, Vec<NodeId>>, HashSet<NodeId>, BTreeMap<NodeId, NodeId>, BTreeSet<NodeId>);

/// Where an unmodelled stroke cap sat on import: on the node, or on the vertex at this index of its network.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StrokeCapSite {
    Node,
    Vertex(usize),
}

/// `fig_metadata` key that holds the [`StrokeCapSite`] of `fig_metadata["strokeCap"]`. A document without it was
/// recorded before the site was kept.
pub(crate) const STROKE_CAP_SITE_KEY: &str = "strokeCapSource";

impl StrokeCapSite {
    pub(crate) fn encode(self) -> String {
        match self {
            Self::Node => "node".into(),
            Self::Vertex(i) => format!("vertex:{i}"),
        }
    }

    pub(crate) fn decode(s: &str) -> Option<Self> {
        match s.strip_prefix("vertex:") {
            Some(i) => i.parse().ok().map(Self::Vertex),
            None => (s == "node").then_some(Self::Node),
        }
    }
}

/// A stroke cap Figma draws that [`StrokeCap`] still has no name for (e.g. `"HIGHLIGHT"`, `"WASHI_TAPE_*"`), on
/// the node or on any vertex of its network, and where it sat. The baked stroke outline carries that decoration;
/// the name is kept in `fig_metadata["strokeCap"]` so that a resize keeps scaling the outline instead of drawing a
/// plain line, and the site in `fig_metadata[STROKE_CAP_SITE_KEY]` so that an export writes it back to the same place.
fn parse_studio_connector_carrier(v: &Value) -> Option<crate::board::StudioConnectorCarrier> {
    if let Some(sc) = v.get("studioConnector") {
        if let Some(s) = sc.as_str() {
            if let Ok(c) = serde_json::from_str(s) {
                return Some(c);
            }
        }
        if let Ok(c) = serde_json::from_value(sc.clone()) {
            return Some(c);
        }
    }
    let pd = v.get("pluginData")?.as_object()?;
    let raw = pd.get("designos-studio:field:studioConnector").or_else(|| pd.get("field:studioConnector"))?.as_str()?;
    serde_json::from_str(raw).ok()
}

fn unmodelled_stroke_cap(v: &Value) -> Option<(&str, StrokeCapSite)> {
    let unmodelled = |c: &&str| !c.is_empty() && crate::vecnet::cap_from(c).is_none();
    fstr(v, "strokeCap").filter(unmodelled).map(|c| (c, StrokeCapSite::Node)).or_else(|| {
        let vertices = v.get("vectorNetwork")?.get("vertices")?.as_array()?;
        vertices.iter().enumerate().find_map(|(i, x)| fstr(x, "strokeCap").filter(unmodelled).map(|c| (c, StrokeCapSite::Vertex(i))))
    })
}

pub(crate) fn fstr<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}
pub(crate) fn fbool(v: &Value, k: &str) -> Option<bool> {
    v.get(k).and_then(Value::as_bool)
}
pub(crate) fn farr<'a>(v: &'a Value, k: &str) -> &'a [Value] {
    v.get(k).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
}

/// Whether `key` is one the model owns on a layer: a key kept as unknown must never be one of these, or the kept
/// copy would come back beside the real field and replace it after the user edits it.
pub(crate) fn is_modelled_key(key: &str) -> bool {
    static KNOWN: std::sync::LazyLock<HashSet<&'static str>> = std::sync::LazyLock::new(|| KNOWN_KEYS.iter().copied().collect());
    KNOWN.contains(key) || override_field(key, false).is_some() || override_field(key, true).is_some()
}

/// Whether an import from binary records (`.fig`, node changes, a clipboard paste, deferred `.fig` pages) keeps
/// unknown keys. It does not: the converter builds each layer's REST object from the fields it maps, so a key the
/// importer does not know is a converter record nothing reads, and scanning for it would cost every layer of a
/// large file. Those imports pass this to the importer, which then never scans or clones unknown keys.
pub(crate) const KEEP_UNKNOWN_KEYS_FROM_BINARY: bool = false;

const KNOWN_KEYS: &[&str] = &[
    "id",
    "type",
    "name",
    "visible",
    "locked",
    "opacity",
    "blendMode",
    "size",
    "relativeTransform",
    "absoluteBoundingBox",
    "fills",
    "strokes",
    "strokeWeight",
    "individualStrokeWeights",
    "strokeAlign",
    "strokeCap",
    "strokeJoin",
    "strokeMiterLimit",
    "strokeMiterAngle",
    "strokeDashes",
    "effects",
    "cornerRadius",
    "rectangleCornerRadii",
    "cornerSmoothing",
    "constraints",
    "layoutSizingHorizontal",
    "layoutSizingVertical",
    "layoutGrow",
    "layoutAlign",
    "layoutPositioning",
    "gridColumnAnchorIndex",
    "gridRowAnchorIndex",
    "gridColumnSpan",
    "gridRowSpan",
    "gridChildHorizontalAlign",
    "gridChildVerticalAlign",
    "minWidth",
    "maxWidth",
    "minHeight",
    "maxHeight",
    "stackChildMarginTop",
    "stackChildMarginRight",
    "stackChildMarginBottom",
    "stackChildMarginLeft",
    "styles",
    "children",
    "pluginData",
    "exportSettings",
    "guides",
    "backgroundColor",
    "componentId",
    "componentKey",
    "propsAreBubbled",
    "overrides",
    "preserveRatio",
    "isMask",
    "maskType",
    "fillGeometry",
    "strokeGeometry",
    "vectorNetwork",
    "arcData",
    "pointCount",
    "starInnerRadius",
    "booleanOperation",
    "characters",
    "style",
    "characterStyleOverrides",
    "styleOverrideTable",
    "layoutMode",
    "layoutGrids",
    "gridColumns",
    "gridColumnsSizing",
    "gridRows",
    "gridRowsSizing",
    "gridAutoTracks",
    "layoutWrap",
    "itemSpacing",
    "counterAxisSpacing",
    "paddingTop",
    "paddingRight",
    "paddingBottom",
    "paddingLeft",
    "primaryAxisAlignItems",
    "counterAxisAlignItems",
    "primaryAxisSizingMode",
    "counterAxisSizingMode",
    "strokesIncludedInLayout",
    "itemReverseZIndex",
    "stackLayoutVersion",
    "exportSettings",
    "hyperlink",
    "detachedSymbolId",
    "figMetadata",
    "motion",
    "isSlot",
    "isSlotContent",
    "slotContentId",
    "overrideLevel",
    "variantPicks",
    "_overrideKey",
    "_uniformScale",
    "textUniformScale",
    "_overrides",
    "_derived",
    "_keptOverrides",
    "_keptOwnKeys",
    "stampType",
    "stampSubType",
    "shapeType",
    "shapeWithTextType",
    "studioConnector",
    // Keys the importer reads from a layer or the exporter writes onto one that the groups above do not
    // name. A key left out would come back from `extra` beside the real field and replace it on export.
    "autoRename",
    "boundVariables",
    "brushType",
    "componentProperties",
    "componentPropertyDefinitions",
    "componentPropertyReferences",
    "description",
    "explicitVariableModes",
    "flowStartingPoints",
    "fontName",
    "fontVariations",
    "hangingList",
    "hangingPunctuation",
    "isMaskOutline",
    "leadingTrim",
    "lineIndentations",
    "lineTypes",
    "listSpacing",
    "lockAspect",
    "maxLines",
    "opentypeFlags",
    "overriddenFields",
    "ownVariantBindings",
    "paragraphIndent",
    "slotContent",
    "sourceLibraryKey",
    "symbolDescription",
    "textAutoResize",
    "textDirection",
    "textTruncation",
    "textWrapStyle",
    "transform",
    "variantPropSpecs",
    // Copies of data the model already holds (the layer's transform, its bounds, its fills).
    "absoluteRenderBounds",
    "background",
    "rotation",
    // Prototype, dev-mode and grid keys that other import passes read from the same layer object.
    "_gridColumnAnchorGuid",
    "_gridColumnTrackIds",
    "_gridRowAnchorGuid",
    "_gridRowTrackIds",
    "annotations",
    "devResources",
    "devStatus",
    "flowStartingPoint",
    "isFixed",
    "isFlowStartingPoint",
    "overflowDirection",
    "overlayBackground",
    "overlayBackgroundAppearance",
    "overlayBackgroundInteraction",
    "overlayPositionType",
    "overlayRelativePosition",
    "preserveScrollPosition",
    "prototypeInteractions",
    "reactions",
    "scrollBehavior",
    "textDecorationSkipInk",
    "transitionDirection",
    "transitionDuration",
    "transitionEasing",
    "transitionNodeID",
    "transitionTimeout",
    "transitionType",
];

/// The keys of a layer's REST object that the model has no field for.
pub(crate) fn node_extra(v: &Value, ty: &str) -> BTreeMap<String, Value> {
    if matches!(ty, "STICKY" | "SHAPE_WITH_TEXT" | "CONNECTOR") {
        return BTreeMap::new();
    }
    v.as_object().into_iter().flat_map(|o| o.iter()).filter(|(k, _)| !is_modelled_key(k)).map(|(k, v)| (k.clone(), v.clone())).collect()
}

pub(crate) fn vec2(v: &Value) -> Option<Vec2> {
    Some(Vec2::new(fnum(v, "x")?, fnum(v, "y")?))
}

pub(crate) fn color(v: &Value) -> Option<Color> {
    Some(Color { r: fnum(v, "r")?, g: fnum(v, "g")?, b: fnum(v, "b")?, a: fnum(v, "a").unwrap_or(1.0) })
}

/// The blend mode an effect carries; absent means Normal.
fn effect_blend(v: &Value) -> BlendMode {
    fstr(v, "blendMode").map(blend).unwrap_or(BlendMode::Normal)
}

/// Maps Figma's REST (`ALPHA` / `VECTOR` / `LUMINANCE`) and `.fig` Kiwi (`ALPHA` / `OUTLINE` / `LUMINANCE`)
/// mask type names to [`MaskType`].
fn parse_mask_type(s: &str) -> Option<MaskType> {
    match s {
        "ALPHA" => Some(MaskType::Alpha),
        "VECTOR" | "OUTLINE" => Some(MaskType::Vector),
        "LUMINANCE" => Some(MaskType::Luminance),
        _ => None,
    }
}

pub(crate) fn blend(s: &str) -> BlendMode {
    match s {
        "PASS_THROUGH" => BlendMode::PassThrough,
        "DARKEN" => BlendMode::Darken,
        "MULTIPLY" => BlendMode::Multiply,
        // No linear burn/dodge in the document model; closest relatives.
        "LINEAR_BURN" => BlendMode::LinearBurn,
        "COLOR_BURN" => BlendMode::ColorBurn,
        "LIGHTEN" => BlendMode::Lighten,
        "SCREEN" => BlendMode::Screen,
        "LINEAR_DODGE" => BlendMode::LinearDodge,
        "COLOR_DODGE" => BlendMode::ColorDodge,
        "OVERLAY" => BlendMode::Overlay,
        "SOFT_LIGHT" => BlendMode::SoftLight,
        "HARD_LIGHT" => BlendMode::HardLight,
        "DIFFERENCE" => BlendMode::Difference,
        "EXCLUSION" => BlendMode::Exclusion,
        "HUE" => BlendMode::Hue,
        "SATURATION" => BlendMode::Saturation,
        "COLOR" => BlendMode::Color,
        "LUMINOSITY" => BlendMode::Luminosity,
        _ => BlendMode::Normal,
    }
}

// ------------------------------------------------------------ paints & effects

/// The reference a shader paint or effect carries, kept whole and never read. REST and plugin JSON name the type `SHADER`
/// and hold the message under `shader`; the flattened `CUSTOM` form (the shape the `.fig` reader hands over) holds it beside
/// `type`. Keys that sit beside a `shader` object are part of the message too and join it, so none is lost. `modelled` names
/// the keys the paint or effect holds as its own fields (opacity, visibility, blend mode): they stay out of the message.
fn shader_ref(v: &Value, modelled: &[&str]) -> ShaderRef {
    let nested = (fstr(v, "type") == Some("SHADER")).then(|| v.get("shader")).flatten();
    let mut raw = serde_json::Map::new();
    if let Some(inner) = nested {
        // a payload that is not an object is kept as it is: the `.fig` export refuses it by name instead of dropping it
        let Some(obj) = inner.as_object() else { return ShaderRef { raw: inner.clone() } };
        raw.extend(obj.iter().filter(|(k, _)| !modelled.contains(&k.as_str())).map(|(k, val)| (k.clone(), val.clone())));
    }
    if let Some(obj) = v.as_object() {
        let container = nested.map(|_| "shader");
        let beside = obj.iter().filter(|(k, _)| !modelled.contains(&k.as_str()) && container != Some(k.as_str()));
        for (k, val) in beside {
            raw.entry(k.clone()).or_insert_with(|| val.clone());
        }
    }
    ShaderRef { raw: Value::Object(raw) }
}

fn parse_image_params(v: &Value) -> ImageParams {
    let transform = v.get("imageTransform").and_then(Value::as_array).and_then(|rows| {
        let r0 = rows.first()?.as_array()?;
        let r1 = rows.get(1)?.as_array()?;
        let m = [num(r0.first()?)?, num(r0.get(1)?)?, num(r0.get(2)?)?, num(r1.first()?)?, num(r1.get(1)?)?, num(r1.get(2)?)?];
        m.iter().all(|x| x.is_finite()).then_some(m)
    });
    let rotation = fnum(v, "rotation").filter(|r| r.is_finite()).unwrap_or(0.0);
    let tile_scale = fnum(v, "scalingFactor").map(clamp_tile_scale).unwrap_or(1.0);
    let adjust = if let Some(flt) = v.get("filters") {
        let f = |k: &str| fnum(flt, k).filter(|x| x.is_finite()).unwrap_or(0.0);
        ImageAdjust {
            exposure: f("exposure"),
            contrast: f("contrast"),
            vibrance: fnum(flt, "vibrance").or_else(|| fnum(flt, "saturation")).filter(|x| x.is_finite()).unwrap_or(0.0),
            temperature: f("temperature"),
            tint: f("tint"),
            highlights: f("highlights"),
            shadows: f("shadows"),
            detail: f("detail"),
            vignette: f("vignette"),
            brightness: f("brightness"),
        }
    } else {
        ImageAdjust::default()
    };
    let color_manage = fbool(v, "imageShouldColorManage");
    let orig_w = v.get("originalImageWidth").and_then(Value::as_u64).and_then(|x| u32::try_from(x).ok()).unwrap_or(0);
    let orig_h = v.get("originalImageHeight").and_then(Value::as_u64).and_then(|x| u32::try_from(x).ok()).unwrap_or(0);
    let original_size = (orig_w > 0 && orig_h > 0).then_some((orig_w, orig_h));
    ImageParams { transform, rotation, tile_scale, adjust, color_manage, original_size }
}

pub(crate) fn parse_paint(v: &Value) -> Option<Paint> {
    let t = fstr(v, "type")?;
    let handles = || -> [Vec2; 3] {
        let h = farr(v, "gradientHandlePositions");
        let g = |i: usize, d: Vec2| h.get(i).and_then(vec2).unwrap_or(d);
        [g(0, Vec2::new(0.5, 0.0)), g(1, Vec2::new(0.5, 1.0)), g(2, Vec2::new(1.0, 0.0))]
    };
    let stops = || -> Vec<GradientStop> {
        farr(v, "gradientStops").iter().filter_map(|s| Some(GradientStop { pos: fnum(s, "position")?, color: s.get("color").and_then(color)? })).collect()
    };
    let kind = match t {
        "SOLID" => PaintKind::Solid(v.get("color").and_then(color).unwrap_or(Color::BLACK)),
        "GRADIENT_LINEAR" => PaintKind::LinearGradient { handles: handles(), stops: stops() },
        "GRADIENT_RADIAL" => PaintKind::RadialGradient { handles: handles(), stops: stops() },
        "GRADIENT_ANGULAR" => PaintKind::AngularGradient { handles: handles(), stops: stops() },
        "GRADIENT_DIAMOND" => PaintKind::DiamondGradient { handles: handles(), stops: stops() },
        "IMAGE" => PaintKind::Image {
            image_ref: fstr(v, "imageRef").or_else(|| fstr(v, "imageHash"))?.to_string(),
            scale_mode: match fstr(v, "scaleMode") {
                Some("FIT") => ImageScaleMode::Fit,
                Some("TILE") => ImageScaleMode::Tile,
                Some("STRETCH") | Some("CROP") => ImageScaleMode::Crop,
                _ => ImageScaleMode::Fill,
            },
            params: parse_image_params(v),
        },
        "SHADER" | "CUSTOM" => PaintKind::Shader(shader_ref(v, &["type", "opacity", "visible", "blendMode"])),
        _ => return None, // EMOJI, VIDEO, ...
    };
    Some(Paint {
        kind,
        opacity: fnum(v, "opacity").unwrap_or(1.0),
        visible: fbool(v, "visible").unwrap_or(true),
        blend: fstr(v, "blendMode").map(blend).unwrap_or(BlendMode::Normal),
    })
}

pub(crate) fn parse_paints(v: Option<&Value>) -> Vec<Paint> {
    v.and_then(Value::as_array).map(|a| a.iter().filter_map(parse_paint).collect()).unwrap_or_default()
}

fn parse_effect(v: &Value) -> Option<Effect> {
    let visible = fbool(v, "visible").unwrap_or(true);
    let radius = fnum(v, "radius").unwrap_or(0.0);
    let col = v.get("color").and_then(color).unwrap_or(Color::BLACK.with_alpha(0.25));
    let offset = v.get("offset").and_then(vec2).unwrap_or(Vec2::ZERO);
    let spread = fnum(v, "spread").unwrap_or(0.0);
    // A number is one size for both sides; an `{x, y}` pair keeps each side, and a pair with one side uses it for both.
    let noise_size = |v: &Value| -> Option<(f32, Option<f32>)> {
        let ns = v.get("noiseSize")?;
        let (x, y) = match fnum(v, "noiseSize") {
            Some(one) => (one, one),
            None => match (fnum(ns, "x"), fnum(ns, "y")) {
                (Some(x), Some(y)) => (x, y),
                (Some(one), None) | (None, Some(one)) => (one, one),
                (None, None) => return None,
            },
        };
        Some(effect_units::noise_size_from_kiwi(x, y))
    };
    let parse_seed = |v: &Value| -> u32 { v.get("seed").and_then(|s| s.as_u64().map(|n| n as u32).or_else(|| num(s).map(|x| x.max(0.0) as u32))).unwrap_or(1) };
    Some(match fstr(v, "type")? {
        "DROP_SHADOW" => Effect::DropShadow {
            color: col,
            offset,
            radius,
            spread,
            visible,
            show_behind: fbool(v, "showShadowBehindNode").unwrap_or(false),
            blend: effect_blend(v),
        },
        "INNER_SHADOW" => Effect::InnerShadow { color: col, offset, radius, spread, visible, blend: effect_blend(v) },
        "LAYER_BLUR" => Effect::LayerBlur { radius, visible },
        "BACKGROUND_BLUR" => Effect::BackgroundBlur { radius, visible },
        // Noise / texture / glass: every field is optional; missing ones fall back to the
        // editor defaults. Names match what `export.rs` and `fig.rs` write.
        "NOISE" => {
            let primary = v.get("color").and_then(color).unwrap_or(Color::BLACK);
            let mode = match fstr(v, "noiseType").map(str::to_ascii_uppercase).as_deref() {
                Some("DUOTONE" | "DUO") => NoiseMode::Duo { color: primary, secondary: v.get("secondaryColor").and_then(color).unwrap_or(Color::WHITE) },
                Some("MULTITONE" | "MULTI") => NoiseMode::Multi,
                _ => NoiseMode::Mono { color: primary },
            };
            let (size, size_y) = noise_size(v).unwrap_or((1.0, None));
            Effect::Noise(NoiseEffect {
                mode,
                size,
                size_y,
                density: fnum(v, "density").unwrap_or(0.5).clamp(0.0, 1.0),
                opacity: fnum(v, "opacity").unwrap_or(0.25).clamp(0.0, 1.0),
                blend: fstr(v, "blendMode").map(blend).unwrap_or(BlendMode::Normal),
                seed: parse_seed(v),
                visible,
            })
        }
        "TEXTURE" | "GRAIN" => {
            let (size, size_y) = noise_size(v).unwrap_or((2.0, None));
            Effect::Texture(TextureEffect {
                size,
                size_y,
                radius: fnum(v, "radius").unwrap_or(2.0),
                clip_to_shape: fbool(v, "clipToShape").unwrap_or(true),
                seed: parse_seed(v),
                visible,
            })
        }
        "GLASS" => Effect::Glass(GlassEffect {
            light_angle: fnum(v, "lightAngle").or_else(|| fnum(v, "specularAngle")).map_or(315.0, effect_units::specular_angle_from_kiwi),
            light_intensity: fnum(v, "lightIntensity").or_else(|| fnum(v, "specularIntensity")).unwrap_or(0.5).clamp(0.0, 1.0),
            refraction: fnum(v, "refraction").or_else(|| fnum(v, "refractionIntensity")).unwrap_or(0.5).clamp(0.0, 1.0),
            depth: fnum(v, "depth").or_else(|| fnum(v, "refractionRadius")).unwrap_or(10.0),
            dispersion: fnum(v, "dispersion").or_else(|| fnum(v, "chromaticAberration")).unwrap_or(0.25).clamp(0.0, 1.0),
            frost: fnum(v, "radius").unwrap_or(4.0),
            splay: fnum(v, "reflectionDistance").unwrap_or(0.0).clamp(0.0, 1.0),
            bevel: fnum(v, "bevelSize").unwrap_or(0.0).max(0.0),
            visible,
        }),
        "SHADER" | "CUSTOM" => Effect::Shader { shader: shader_ref(v, &["type", "visible"]), visible },
        _ => return None,
    })
}

/// `exportSettings` of a node: format, suffix and the SCALE / WIDTH / HEIGHT constraint.
pub(crate) fn parse_export_settings(v: &Value) -> Vec<ExportPreset> {
    farr(v, "exportSettings")
        .iter()
        .map(|e| {
            let format = match fstr(e, "format").unwrap_or("PNG").to_ascii_uppercase().as_str() {
                "JPG" | "JPEG" => ExportFileFormat::Jpg,
                "SVG" => ExportFileFormat::Svg,
                "PDF" => ExportFileFormat::Pdf,
                _ => ExportFileFormat::Png,
            };
            let c = e.get("constraint");
            let value = c.and_then(|c| fnum(c, "value")).unwrap_or(1.0);
            let constraint = match c.and_then(|c| fstr(c, "type")) {
                Some("WIDTH") => ExportConstraint::Width(value),
                Some("HEIGHT") => ExportConstraint::Height(value),
                _ => ExportConstraint::Scale(value),
            };
            ExportPreset { format, constraint, suffix: fstr(e, "suffix").unwrap_or("").to_string() }
        })
        .collect()
}

/// `guides` of a page or frame: `[{axis: "X" | "Y", offset}]`.
fn parse_guides(v: &Value, frame: Option<NodeId>) -> Vec<Guide> {
    farr(v, "guides")
        .iter()
        .filter_map(|g| {
            let axis = match fstr(g, "axis")?.to_ascii_uppercase().as_str() {
                "X" => GuideAxis::X,
                "Y" => GuideAxis::Y,
                _ => return None,
            };
            Some(Guide { axis, offset: fnum(g, "offset")?, frame })
        })
        .collect()
}

fn parse_grid(v: &Value) -> Option<LayoutGrid> {
    let visible = fbool(v, "visible").unwrap_or(true);
    let col = v.get("color").and_then(color).unwrap_or(Color::rgba(255, 0, 0, 25));
    let count = match v.get("count") {
        Some(c) => match c.as_i64() {
            Some(n) if n < 0 || n >= i64::from(i32::MAX) => 0,
            Some(n) => n as u32,
            None => c.as_u64().map(|n| if n >= i32::MAX as u64 { 0 } else { n as u32 }).unwrap_or(5),
        },
        None => 5,
    };
    let gutter = fnum(v, "gutterSize").unwrap_or(0.0);
    let offset = fnum(v, "offset").unwrap_or(0.0);
    let alignment = match fstr(v, "alignment") {
        Some("MIN") | Some("LEFT") | Some("TOP") => LayoutGridAlign::Min,
        Some("CENTER") => LayoutGridAlign::Center,
        Some("MAX") | Some("RIGHT") | Some("BOTTOM") => LayoutGridAlign::Max,
        _ => LayoutGridAlign::Stretch,
    };
    // a missing width is 0 (equal-width stripes), as the exporters write it; only the inspector
    // gives a new non-stretch guide a starting width
    let section_size = fnum(v, "sectionSize").unwrap_or(0.0);
    match fstr(v, "pattern")? {
        "GRID" => Some(LayoutGrid::Grid { size: fnum(v, "sectionSize").unwrap_or(10.0), color: col, visible }),
        "COLUMNS" => Some(LayoutGrid::Columns { count, gutter, offset, section_size, alignment, color: col, visible }),
        "ROWS" => Some(LayoutGrid::Rows { count, gutter, offset, section_size, alignment, color: col, visible }),
        _ => None,
    }
}

// ------------------------------------------------------------ text

/// Byte offset of each UTF-16 unit boundary: `out[u]` is the byte offset where
/// UTF-16 index `u` falls (low surrogates map to the end of their character).
pub(crate) fn utf16_to_byte_offsets(s: &str) -> Vec<usize> {
    let mut out = Vec::with_capacity(s.len() + 1);
    for (b, c) in s.char_indices() {
        out.push(b);
        if c.len_utf16() == 2 {
            out.push(b + c.len_utf8());
        }
    }
    out.push(s.len());
    out
}

/// An instance text override either links the style it names or drops the
/// inherited one. Bindings the override does not restate go with the link, so
/// the new style's own bindings (or the raw values, when there is no style)
/// are what [`designos_doc::resolve_node`] applies. Fill bindings stay.
fn apply_text_style_link(n: &mut Node, set: &Value) {
    let clear = fbool(set, "_clearTextStyle") == Some(true);
    let linked = set.get("styles").and_then(|s| s.get("text")).and_then(Value::as_str);
    if !clear && linked.is_none() {
        return;
    }
    if let Some(sid) = linked.filter(|_| !clear) {
        n.style_refs.insert("text".into(), sid.to_string());
    } else {
        n.style_refs.remove("text");
    }
    let restated = crate::variables::parse_node_variables(set).bindings;
    for key in [
        "fontFamily",
        "fontStyle",
        "fontSize",
        "fontWeight",
        "lineHeight",
        "letterSpacing",
        "paragraphSpacing",
        "paragraphIndent",
        "listSpacing",
        "leadingTrim",
    ] {
        if !restated.contains_key(key) {
            n.variables.bindings.remove(key);
        }
    }
}

/// An instance fill or stroke override either links the style it names or drops
/// the inherited one when it supplies paints or detaches the link.
fn apply_paint_style_links(n: &mut Node, set: &Value) {
    let is_text = matches!(n.kind, NodeKind::Text(_));
    for (paints_key, slot, clear_key, field) in [
        ("fills", "fill", "_clearFillStyle", if is_text { OverrideField::TextStyle } else { OverrideField::Fills }),
        ("strokes", "stroke", "_clearStrokeStyle", OverrideField::Stroke),
    ] {
        let clear = fbool(set, clear_key) == Some(true);
        let linked = set.get("styles").and_then(|s| s.get(slot)).and_then(Value::as_str).filter(|s| !s.is_empty());
        let has_paints = set.get(paints_key).is_some();
        if !clear && linked.is_none() && !has_paints {
            continue;
        }
        if let Some(sid) = linked.filter(|_| !clear) {
            n.style_refs.insert(slot.into(), sid.to_string());
        } else {
            n.style_refs.remove(slot);
        }
        n.component.overrides.insert(field);
    }
}

/// An instance effect override either links the style it names or drops the
/// inherited one when it supplies effects or detaches the link.
fn apply_effect_style_link(n: &mut Node, set: &Value) {
    let clear = fbool(set, "_clearEffectStyle") == Some(true);
    let linked = set.get("styles").and_then(|s| s.get("effect")).and_then(Value::as_str).filter(|s| !s.is_empty());
    let has_effects = set.get("effects").is_some();
    if fbool(set, "_inheritedEffectLink") == Some(true) {
        // The link the instance inherits from its main: restated, not overridden.
        if let Some(sid) = linked {
            n.style_refs.insert("effect".into(), sid.to_string());
        }
        return;
    }
    if !clear && linked.is_none() && !has_effects {
        return;
    }
    if let Some(sid) = linked.filter(|_| !clear) {
        n.style_refs.insert("effect".into(), sid.to_string());
    } else {
        n.style_refs.remove("effect");
    }
    n.component.overrides.insert(OverrideField::Effects);
}

/// Applies the (possibly partial) REST `TypeStyle` fields in `v` onto `ts`.
pub(crate) fn apply_type_style(ts: &mut TextStyle, v: &Value) {
    if let Some(f) = fstr(v, "fontFamily") {
        ts.font_family = f.to_string();
    }
    if let Some(w) = fnum(v, "fontWeight") {
        ts.set_font_weight(w.round().clamp(1.0, 1000.0) as u16);
    }
    if let Some(i) = fbool(v, "italic") {
        ts.italic = i;
    }
    if let Some(s) = fnum(v, "fontSize") {
        ts.font_size = s;
    }
    if let Some(a) = fstr(v, "textAlignHorizontal") {
        ts.align_h = match a {
            "CENTER" => TextAlignH::Center,
            "RIGHT" => TextAlignH::Right,
            "JUSTIFIED" => TextAlignH::Justified,
            _ => TextAlignH::Left,
        };
    }
    if let Some(a) = fstr(v, "textAlignVertical") {
        ts.align_v = match a {
            "CENTER" => TextAlignV::Center,
            "BOTTOM" => TextAlignV::Bottom,
            _ => TextAlignV::Top,
        };
    }
    if let Some(l) = fnum(v, "letterSpacing") {
        ts.letter_spacing = l;
    }
    if let Some(p) = fnum(v, "paragraphSpacing") {
        ts.paragraph_spacing = p;
    }
    if let Some(p) = fnum(v, "paragraphIndent") {
        ts.paragraph_indent = p.max(0.0);
    }
    if let Some(p) = fnum(v, "listSpacing") {
        ts.list_spacing = p.max(0.0);
    }
    match fstr(v, "leadingTrim") {
        Some("CAP_HEIGHT") => ts.leading_trim = LeadingTrim::CapHeight,
        Some("NONE") => ts.leading_trim = LeadingTrim::None,
        _ => {}
    }
    // Percentage spacing from a partial `.fig` override: resolved against the final size.
    if let Some(p) = fnum(v, "letterSpacingPercent") {
        ts.letter_spacing = p / 100.0 * ts.font_size;
    }
    match fstr(v, "lineHeightUnit") {
        Some("PIXELS") => {
            if let Some(px) = fnum(v, "lineHeightPx") {
                ts.line_height = LineHeight::Pixels(px);
            }
        }
        Some("FONT_SIZE_%") => {
            if let Some(p) = fnum(v, "lineHeightPercentFontSize").or_else(|| fnum(v, "lineHeightPercent")) {
                ts.line_height = LineHeight::Percent(p);
            }
        }
        Some(_) => ts.line_height = LineHeight::Auto,
        None => {
            if let Some(px) = fnum(v, "lineHeightPx") {
                ts.line_height = LineHeight::Pixels(px);
            }
        }
    }
    if let Some(c) = fstr(v, "textCase") {
        ts.case = match c {
            "UPPER" => TextCase::Upper,
            "LOWER" => TextCase::Lower,
            "TITLE" => TextCase::Title,
            "SMALL_CAPS" | "SMALL_CAPS_FORCED" => TextCase::SmallCaps,
            _ => TextCase::Original,
        };
    }
    if let Some(d) = fstr(v, "textDecoration") {
        ts.decoration = match d {
            "UNDERLINE" => TextDecoration::Underline,
            "STRIKETHROUGH" => TextDecoration::Strikethrough,
            _ => TextDecoration::None,
        };
    }
    if let Some(f) = v.get("opentypeFlags") {
        crate::textfmt::merge_features(&mut ts.features, crate::textfmt::features_from_flags(f));
    }
    if let Some(fvs) = v.get("fontVariations") {
        if let Some(arr) = fvs.as_array() {
            for fv in arr {
                let Some(val) = fnum(fv, "value") else { continue };
                let tag = fstr(fv, "axisName").filter(|s| !s.is_empty()).map(String::from).or_else(|| {
                    let t = fv.get("axisTag")?.as_u64()? as u32;
                    let bytes = t.to_be_bytes();
                    std::str::from_utf8(&bytes).ok().map(|s| s.trim_end_matches(' ').to_string())
                });
                if let Some(tag) = tag.filter(|t| !t.is_empty()) {
                    ts.set_axis(&tag, val);
                }
            }
        } else if let Some(obj) = fvs.as_object() {
            for (tag, val) in obj {
                if let Some(val) = num(val) {
                    ts.set_axis(tag, val);
                }
            }
        }
    }
    if let Some(f) = v.get("fills") {
        ts.fills = parse_paints(Some(f));
    }
}

fn auto_resize(s: &str) -> TextAutoResize {
    match s {
        "WIDTH_AND_HEIGHT" => TextAutoResize::WidthAndHeight,
        "HEIGHT" => TextAutoResize::Height,
        "TRUNCATE" => TextAutoResize::Truncate,
        _ => TextAutoResize::None,
    }
}

// ------------------------------------------------------------ importer

/// Document-wide cap on cloned nodes created while expanding component instances during a single import.
///
/// Kept well above any real design kit (`Simple Design System`, `Polaris`, `Material 3`, `iOS 26`, and `enterprise-client.fig`
/// stay under 450,000 cloned nodes) while bounding a 5,000-link chain to a deterministic ceiling.
pub const MAX_IMPORT_CLONES: usize = 8_000_000;

/// Alias for [`MAX_IMPORT_CLONES`].
pub const CLONE_BUDGET_TOTAL: usize = MAX_IMPORT_CLONES;

/// Per-instance cap on cloned nodes so a single runaway component still stops early even when the global budget has room.
pub const PER_INSTANCE_CLONE_BUDGET: usize = 50_000;

/// Non-fatal summary reported alongside an imported [`Document`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// How many component instances were left unexpanded because expanding them would exceed [`CLONE_BUDGET_TOTAL`].
    pub instances_left_unexpanded: usize,
    /// How many variable bindings on effect fields the importer read and did not carry: each bound field of a glass
    /// (other than its frost radius) and of a noise (other than its colour and opacity) on every layer and effect
    /// style. The field keeps its stored value; only the binding is dropped.
    pub dropped_variable_bindings: usize,
    /// How many `VARIABLE_OVERRIDE` nodes the file holds and the importer did not read. Their layout is not known
    /// (no real sample), so an extended collection that Figma stored through them arrives without those overrides.
    pub dropped_variable_overrides: usize,
    /// How many distinct variables the document's bindings refer to that are absent from the document's variables.
    ///
    /// Every binding counts, whatever it binds (fills, strokes, effects, gradient stops, text metrics or any other
    /// property), on layers and on shared styles alike. A variable counts once however many bindings name it.
    /// The bindings remain attached to the document, so importing the variables later (for example a Figma
    /// `variables/local` response) resolves them. Callers use this count to tell the user the variables are missing.
    pub missing_variable_bindings: usize,
    /// How many texts lost the data Figma stored with them (`derivedTextData`: glyph outlines, decoration bars, lines)
    /// because it did not fit the import's allowance for such data, or could not be written in Studio's schema. A `.fig`
    /// import keeps 64 MiB of the file's own bytes, and 128 MiB more of the data Figma stored for the texts inside instances
    /// (their `derivedTextData` in `derivedSymbolData`); a paste from Figma keeps 4 MiB of both together. A text over it is
    /// counted, and shapes with its own font like any text that has no stored data. A payload under 2 MB is bounded by its own
    /// size and counts nothing for the allowance.
    ///
    /// Kept data counts toward the decode value cap; the allowance bounds what is retained, at about two bytes per wire
    /// byte (the bytes, the glyph table and the snapshot of the text). Nothing is built into outlines when a file opens.
    pub dropped_stored_glyphs: usize,
    /// How many records of the file a `.fig` open keeps ranges of (see [`designos_doc::FigKeptStore`]); 0 for any other import.
    pub kept_records: usize,
    /// How many fields the open left out of the store because the file's definition of them is not the one Studio writes with.
    pub kept_fields_not_conformed: usize,
    /// How many records the open left out of the store because they passed a bound: their size, their field count, the arena's
    /// size, or the disk the arena could not be spilled to.
    pub dropped_kept_records: usize,
    /// How many heavy fields (`editInfo`, `derivedImmutableFrameData`) the open left out because keeping them would have taken
    /// the decoder past its value or zero-size cap.
    pub kept_fields_over_decode_cap: usize,
}

struct Ctx<'a> {
    doc: Document,
    blobs: &'a [&'a [u8]],
    fast_derived_map: Option<&'a mut HashMap<String, Vec<crate::fig::FastDerivedEntry>>>,
    large_file: bool,
    ids: BTreeMap<String, NodeId>,
    /// (instance, REST componentId)
    instances: Vec<(NodeId, String)>,
    /// Instances whose component is not in this file (library components of
    /// other files), by REST componentId.
    unresolved: Vec<(NodeId, String)>,
    component_keys: BTreeMap<String, String>,
    /// `.fig` instance overrides / derived data, keyed by instance.
    overrides: BTreeMap<NodeId, Overrides>,
    next_clone: u64,
    clone_budget_total: usize,
    cloned_nodes: usize,
    budget_exhausted: bool,
    unexpanded_instances: BTreeSet<NodeId>,
    /// `.fig` override keys (`_overrideKey`): the id override paths use for a
    /// node. Clones inherit the key of the node they copy.
    override_keys: HashMap<NodeId, std::sync::Arc<str>>,
    col_anchor_guids: HashMap<NodeId, String>,
    row_anchor_guids: HashMap<NodeId, String>,
    grid_col_track_ids: HashMap<NodeId, Vec<String>>,
    grid_row_track_ids: HashMap<NodeId, Vec<String>>,
    no_auto_layout: HashSet<NodeId>,
    /// The style id Figma gave each style run of a text layer, in run order (see `FigTextGeometry::run_sids`). Only a text
    /// with runs has an entry; `stored_text_import::attach` takes them.
    text_run_sids: HashMap<NodeId, Vec<u32>>,
    /// The style ids of the runs a text override built for a copy inside an instance, in run order. A copy that keeps the
    /// component's runs has no entry and takes the ids of the component's geometry. An override rebuilds the runs from its
    /// own table, so the ids Figma stored for the copy name that table's entries, not the component's.
    copy_run_sids: HashMap<NodeId, Vec<u32>>,
    /// The layer-level `textDecoration` the last override entry gave each text copy, as Figma stores it: it draws only while the copy
    /// has no text style link, so it is decided again whenever an entry changes the link (an outer entry can detach what an inner
    /// entry decorated).
    copy_layer_decoration: HashMap<NodeId, TextDecoration>,
    /// The wire bytes of the `derivedTextData` of each text node change of a binary import, by the node's guid (`"s:l"`),
    /// until `stored_text_import::attach` gives them to the nodes.
    text_wires: HashMap<String, std::sync::Arc<[u8]>>,
    /// The data Figma stored for the texts inside each instance of a binary import (`derivedSymbolData`), by the instance's
    /// guid, until the instance's overrides are built.
    nested_texts: crate::stored_text_import::NestedTexts,
    /// `.fig` `uniformScaleFactor` of instances made with the scale tool.
    scales: BTreeMap<NodeId, f32>,
    /// Library components and sets of `.fig` internal canvases: node ->
    /// (`componentKey`, `sourceLibraryKey`).
    library_keys: BTreeMap<NodeId, (String, Option<String>)>,
    /// Instance-swap property values naming a component by REST id:
    /// (node, property name, REST component id, is a definition default).
    pending_swaps: Vec<(NodeId, String, String, bool)>,
    /// REST `overrides` entries: (instance, node id inside it, field names).
    rest_overrides: Vec<(NodeId, String, Vec<String>)>,
    /// Instance nodes whose source payload carries a node-level aspect-lock field.
    /// Presence matters because `false` is a meaningful value, even though it is the
    /// document model's default.
    node_lock_fields: HashSet<NodeId>,
    /// Prototype data to resolve once every node id is known.
    proto: Vec<(NodeId, Value)>,
    /// Overlay presentation of potential overlay destinations, by REST id.
    overlay_props: BTreeMap<String, Value>,
    /// `flowStartingPoints` of each page.
    flow_pages: Vec<(NodeId, Value)>,
    /// Memoized SVG path parses across base nodes and overrides.
    path_cache: HashMap<String, Path>,
    /// Memoized direct binary blob path parses.
    blob_cache: HashMap<(usize, bool), Path>,
    /// Components whose nested instances have already been expanded.
    expanded_comps: HashSet<NodeId>,
    /// Whether any node carries an instance-swap property value (set once before instances are expanded).
    has_instance_swap_values: bool,
    /// Whether any `CONNECTOR` node was encountered during import.
    has_connectors: bool,
    /// Keep the REST keys the model has no field for in `Node::extra`. Off for `.fig`, node-change and clipboard
    /// imports: their converter leaves records that nothing reads, so those paths never scan or clone them.
    keep_unknown_keys: bool,
    connectors: Vec<(NodeId, Option<String>, Option<String>)>,
    /// Deferred multi-page hydrator state assembled during `finish`.
    deferred_pending: Option<DeferredHydration>,
    /// The mains a deferred page's hydration is about to write into (see [`crate::component_fingerprint::MainTrust`]).
    loader_writes: Option<crate::component_fingerprint::LoaderWrites>,
    /// Ids of the text styles the file holds (the `styles` map entries of type TEXT). A text link to any other id names a
    /// style that is not in the file.
    text_style_ids: std::sync::Arc<HashSet<String>>,
}

/// Overrides carried on `.fig` instance JSON as `_overrides` / `_derived`:
/// `[{"path": ["1:6", ...], "set": {<partial REST node fields>}}]`.
#[derive(Default, Debug, Clone)]
struct Overrides {
    set: Vec<OverrideEntry>,
    derived: Vec<OverrideEntry>,
    fast_derived: Vec<crate::fig::FastDerivedEntry>,
    /// The data Figma stored for the texts inside the instance (`derivedTextData` in `derivedSymbolData`), by path. It is a
    /// cache of the same kind as `fast_derived` and is refused with it when a main changed under an unopened page.
    texts: Vec<crate::stored_text_import::NestedTextEntry>,
    /// The entries of `symbolOverrides` as the file states them (`_keptOverrides`, text only a `.fig` writer reads).
    /// Present only for files large enough to defer pages; it goes with the instance's overrides once they are applied.
    kept: Option<Box<str>>,
    /// The keys the instance's own entry carries in the file (`_keptOwnKeys`), which name the fields it overrides on the
    /// instance itself (see [`crate::own_entry_keys`]). Present with `kept`.
    own_keys: Vec<Box<str>>,
}

#[derive(Debug, Clone)]
struct OverrideEntry {
    path: Vec<String>,
    set: Value,
}

fn parse_override_entries(v: Option<&Value>) -> Vec<OverrideEntry> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|e| {
                    let path = e.get("path")?.as_array()?.iter().filter_map(|s| s.as_str().map(String::from)).collect();
                    Some(OverrideEntry { path, set: e.get("set")?.clone() })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn own_keys_of(v: Option<&Value>) -> Vec<Box<str>> {
    v.and_then(Value::as_array).map(|a| a.iter().filter_map(|k| k.as_str().map(Box::from)).collect()).unwrap_or_default()
}

fn take_override_entries(v: Option<&mut Value>) -> Vec<OverrideEntry> {
    v.and_then(Value::as_array_mut)
        .map(|a| {
            std::mem::take(a)
                .into_iter()
                .filter_map(|mut e| {
                    let path = e
                        .get_mut("path")?
                        .as_array_mut()?
                        .iter_mut()
                        .filter_map(|p| match std::mem::take(p) {
                            Value::String(s) => Some(s),
                            _ => None,
                        })
                        .collect();
                    let set = std::mem::take(e.get_mut("set")?);
                    Some(OverrideEntry { path, set })
                })
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Clone, Copy)]
struct ParentInfo {
    /// Absolute bounding-box origin of the parent, for the no-transform fallback.
    origin: Vec2,
    layout: Option<LayoutDirection>,
}

/// Parses REST JSON text (rejecting pathologically deep nesting).
pub(crate) fn parse_json_text(json: &str) -> Result<Value, FigError> {
    let mut depth = 0usize;
    let mut in_str = false;
    let mut esc = false;
    for &b in json.as_bytes() {
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'[' | b'{' => {
                depth += 1;
                if depth > 600 {
                    return Err(FigError::Unsupported("JSON nesting too deep".into()));
                }
            }
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    let mut de = serde_json::Deserializer::from_str(json);
    de.disable_recursion_limit();
    let v = serde::Deserialize::deserialize(&mut de)?;
    de.end()?;
    Ok(v)
}

pub fn import_rest_json(json: &str) -> Result<Document, FigError> {
    import_rest_json_with_report(json).map(|(doc, _)| doc)
}

/// Imports a Figma REST JSON document and returns an [`ImportReport`] describing any instances left unexpanded by
/// [`CLONE_BUDGET_TOTAL`].
pub fn import_rest_json_with_report(json: &str) -> Result<(Document, ImportReport), FigError> {
    import_rest_json_with_budget(json, CLONE_BUDGET_TOTAL)
}

/// [`import_rest_json_with_report`] with a caller-specified global clone budget (used by tests to exercise budget exhaustion).
pub fn import_rest_json_with_budget(json: &str, clone_budget_total: usize) -> Result<(Document, ImportReport), FigError> {
    let v = parse_json_text(json)?;
    import_rest_value_with_blobs_and_budget(&v, true, &[], None, clone_budget_total, true)
}

#[cfg(test)]
pub(crate) fn import_rest_value(v: &Value, expand_instances: bool) -> Result<Document, FigError> {
    import_rest_value_with_blobs(v, expand_instances, &[], None, true)
}

/// Maps an already-parsed REST-shaped value. `expand_instances` clones the
/// component subtree into childless instances (used by `.fig`, where instance
/// children are often not stored).
pub(crate) fn import_rest_value_owned_with_budget<'a>(
    mut v: Value,
    expand_instances: bool,
    blobs: &'a [&'a [u8]],
    fast_derived_map: Option<&'a mut HashMap<String, Vec<crate::fig::FastDerivedEntry>>>,
    texts: crate::stored_text_import::ImportedTexts,
    clone_budget_total: usize,
    keep_unknown_keys: bool,
) -> Result<(Document, ImportReport), FigError> {
    if crate::board::is_figjam(&v) {
        return import_rest_value_with_text_wires(&v, expand_instances, blobs, fast_derived_map, texts, clone_budget_total, keep_unknown_keys);
    }
    let has_doc = v.get("document").is_some();
    if !has_doc && fstr(&v, "type").is_none() {
        return Err(FigError::Format("REST JSON has no `document`".into()));
    }
    let doc_name = fstr(&v, "name").unwrap_or("Untitled").to_string();
    let large_file = fast_derived_map.is_some();
    let mut cx = Ctx {
        doc: Document::new(&doc_name),
        blobs,
        fast_derived_map,
        large_file,
        ids: BTreeMap::new(),
        instances: Vec::new(),
        unresolved: Vec::new(),
        component_keys: BTreeMap::new(),
        overrides: BTreeMap::new(),
        next_clone: 0,
        clone_budget_total,
        cloned_nodes: 0,
        budget_exhausted: false,
        unexpanded_instances: BTreeSet::new(),
        override_keys: HashMap::new(),
        col_anchor_guids: HashMap::new(),
        row_anchor_guids: HashMap::new(),
        grid_col_track_ids: HashMap::new(),
        grid_row_track_ids: HashMap::new(),
        no_auto_layout: HashSet::new(),
        text_run_sids: HashMap::new(),
        copy_run_sids: HashMap::new(),
        copy_layer_decoration: HashMap::new(),
        text_wires: texts.wires,
        nested_texts: texts.nested,
        scales: BTreeMap::new(),
        library_keys: BTreeMap::new(),
        pending_swaps: Vec::new(),
        rest_overrides: Vec::new(),
        node_lock_fields: HashSet::new(),
        proto: Vec::new(),
        overlay_props: BTreeMap::new(),
        flow_pages: Vec::new(),
        path_cache: HashMap::new(),
        blob_cache: HashMap::with_capacity(blobs.len()),
        expanded_comps: HashSet::new(),
        text_style_ids: text_style_ids_of(v.get("styles")),
        has_instance_swap_values: false,
        has_connectors: false,
        keep_unknown_keys,
        connectors: Vec::new(),
        deferred_pending: None,
        loader_writes: None,
    };
    for section in ["components", "componentSets"] {
        if let Some(comps) = v.get(section).and_then(Value::as_object) {
            for (id, c) in comps {
                if let Some(k) = fstr(c, "key") {
                    cx.component_keys.insert(id.clone(), k.to_string());
                }
            }
        }
    }
    let doc_lint_ignores =
        v.get("document").and_then(|d| d.get("pluginData")).and_then(|pd| pd.get("designos:lint_ignores")).and_then(Value::as_str).map(str::to_string);
    let doc_color_profile = v.get("document").and_then(|d| fstr(d, "documentColorProfile")).map(ColorProfile::from_figma_name);
    let pages: Vec<Value> = if has_doc {
        let root = v.get_mut("document").unwrap();
        if fstr(root, "type") == Some("CANVAS") {
            vec![std::mem::take(root)]
        } else {
            root.get_mut("children")
                .and_then(Value::as_array_mut)
                .map(|arr| std::mem::take(arr).into_iter().filter(|c| fstr(c, "type") == Some("CANVAS")).collect())
                .unwrap_or_default()
        }
    } else if fstr(&v, "type") == Some("CANVAS") {
        vec![std::mem::take(&mut v)]
    } else {
        v.get_mut("children")
            .and_then(Value::as_array_mut)
            .map(|arr| std::mem::take(arr).into_iter().filter(|c| fstr(c, "type") == Some("CANVAS")).collect())
            .unwrap_or_default()
    };
    for p in pages {
        cx.import_page_owned(p);
    }
    let library_pages: Vec<Value> = v.get_mut("libraryPages").and_then(Value::as_array_mut).map(std::mem::take).unwrap_or_default();
    if !library_pages.is_empty() {
        let lib = ensure_library_page(&mut cx.doc);
        let info = ParentInfo { origin: Vec2::ZERO, layout: None };
        for mut p in library_pages {
            note_internal_canvas_guid(&mut cx.doc, lib, p.get("id").and_then(Value::as_str));
            let children: Vec<Value> = p.get_mut("children").and_then(Value::as_array_mut).map(std::mem::take).unwrap_or_default();
            drop(p);
            for c in children {
                cx.import_node_owned(c, lib, info, 0);
            }
        }
    }
    if cx.doc.nodes.len() > 10_000 {
        crate::fig::release_os_memory();
    }
    cx.finish(expand_instances)?;
    restore_lint_ignores(&mut cx.doc, &cx.ids, doc_lint_ignores.as_deref());
    cx.doc.color_profile = doc_color_profile.unwrap_or_default();
    cx.register_library_assets();
    cx.doc.kind = DocumentKind::Design;
    if !cx.connectors.is_empty() {
        crate::board::link_connector_list(&mut cx.doc, &cx.ids, &cx.connectors);
    }
    cx.link_remote_components(&v);
    crate::variables::import_variables_value(&mut cx.doc, &v);
    designos_doc::settle_bound_props(&mut cx.doc);
    apply_style_node_values(&mut cx.doc, v.get("styles"));
    cx.doc.style_meta = style_meta(v.get("styles"), &cx.doc);
    let missing_variable_bindings = count_missing_variable_bindings(&cx.doc);
    drop(v);
    let report = ImportReport {
        instances_left_unexpanded: cx.unexpanded_instances.len(),
        dropped_variable_bindings: 0,
        dropped_variable_overrides: 0,
        missing_variable_bindings,
        dropped_stored_glyphs: 0,
        ..Default::default()
    };
    cx.install_deferred_hydrator();
    let mut doc = cx.doc;
    // Last, once everything a solve reads is settled and the page loader is in place, as for any later sync.
    designos_doc::record_requested_imported_layouts(&mut doc);
    drop(cx.override_keys);
    drop(cx.ids);
    drop(cx.instances);
    drop(cx.blob_cache);
    drop(cx.path_cache);
    if doc.nodes.len() > 10_000 {
        crate::fig::release_os_memory();
    }
    Ok((doc, report))
}

fn restore_lint_ignores(doc: &mut Document, ids: &BTreeMap<String, NodeId>, raw_ignores: Option<&str>) {
    let Some(raw) = raw_ignores else { return };
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(raw) else { return };
    for item in items {
        let Some(rule) = fstr(&item, "rule") else { continue };
        let node = fstr(&item, "guid")
            .and_then(|g| ids.get(g).copied())
            .or_else(|| item.get("node").and_then(Value::as_u64).map(NodeId).filter(|&nid| doc.get(nid).is_some()));
        let Some(node) = node else { continue };
        let property = fstr(&item, "property").unwrap_or("").to_string();
        doc.check_designs.ignored.insert(designos_doc::IgnoreKey { node, rule: rule.to_string(), property });
    }
}

#[cfg(test)]
pub(crate) fn import_rest_value_with_blobs<'a>(
    v: &'a Value,
    expand_instances: bool,
    blobs: &'a [&'a [u8]],
    fast_derived_map: Option<&'a mut HashMap<String, Vec<crate::fig::FastDerivedEntry>>>,
    keep_unknown_keys: bool,
) -> Result<Document, FigError> {
    import_rest_value_with_blobs_and_budget(v, expand_instances, blobs, fast_derived_map, CLONE_BUDGET_TOTAL, keep_unknown_keys).map(|(doc, _)| doc)
}

pub(crate) fn import_rest_value_with_blobs_and_budget<'a>(
    v: &'a Value,
    expand_instances: bool,
    blobs: &'a [&'a [u8]],
    fast_derived_map: Option<&'a mut HashMap<String, Vec<crate::fig::FastDerivedEntry>>>,
    clone_budget_total: usize,
    keep_unknown_keys: bool,
) -> Result<(Document, ImportReport), FigError> {
    import_rest_value_with_text_wires(v, expand_instances, blobs, fast_derived_map, Default::default(), clone_budget_total, keep_unknown_keys)
}

/// [`import_rest_value_with_blobs_and_budget`] for a binary import that took the stored data of its texts out of the node
/// changes: `text_wires` holds their wire bytes by node guid.
pub(crate) fn import_rest_value_with_text_wires<'a>(
    v: &'a Value,
    expand_instances: bool,
    blobs: &'a [&'a [u8]],
    fast_derived_map: Option<&'a mut HashMap<String, Vec<crate::fig::FastDerivedEntry>>>,
    texts: crate::stored_text_import::ImportedTexts,
    clone_budget_total: usize,
    keep_unknown_keys: bool,
) -> Result<(Document, ImportReport), FigError> {
    let root = match v.get("document") {
        Some(d) => d,
        None if fstr(v, "type").is_some() => v,
        None => return Err(FigError::Format("REST JSON has no `document`".into())),
    };
    let doc_lint_ignores = root.get("pluginData").and_then(|pd| pd.get("designos:lint_ignores")).and_then(Value::as_str);
    let doc_color_profile = fstr(root, "documentColorProfile").map(ColorProfile::from_figma_name);
    let large_file = fast_derived_map.is_some();
    let mut cx = Ctx {
        doc: Document::new(fstr(v, "name").unwrap_or("Untitled")),
        blobs,
        fast_derived_map,
        large_file,
        ids: BTreeMap::new(),
        instances: Vec::new(),
        unresolved: Vec::new(),
        component_keys: BTreeMap::new(),
        overrides: BTreeMap::new(),
        next_clone: 0,
        clone_budget_total,
        cloned_nodes: 0,
        budget_exhausted: false,
        unexpanded_instances: BTreeSet::new(),
        override_keys: HashMap::new(),
        col_anchor_guids: HashMap::new(),
        row_anchor_guids: HashMap::new(),
        grid_col_track_ids: HashMap::new(),
        grid_row_track_ids: HashMap::new(),
        no_auto_layout: HashSet::new(),
        text_run_sids: HashMap::new(),
        copy_run_sids: HashMap::new(),
        copy_layer_decoration: HashMap::new(),
        text_wires: texts.wires,
        nested_texts: texts.nested,
        scales: BTreeMap::new(),
        library_keys: BTreeMap::new(),
        pending_swaps: Vec::new(),
        rest_overrides: Vec::new(),
        node_lock_fields: HashSet::new(),
        proto: Vec::new(),
        overlay_props: BTreeMap::new(),
        flow_pages: Vec::new(),
        path_cache: HashMap::new(),
        blob_cache: HashMap::with_capacity(blobs.len()),
        expanded_comps: HashSet::new(),
        text_style_ids: text_style_ids_of(v.get("styles")),
        has_instance_swap_values: false,
        has_connectors: false,
        keep_unknown_keys,
        connectors: Vec::new(),
        deferred_pending: None,
        loader_writes: None,
    };
    for section in ["components", "componentSets"] {
        if let Some(comps) = v.get(section).and_then(Value::as_object) {
            for (id, c) in comps {
                if let Some(k) = fstr(c, "key") {
                    cx.component_keys.insert(id.clone(), k.to_string());
                }
            }
        }
    }
    let pages: Vec<&Value> = match fstr(root, "type") {
        Some("CANVAS") => vec![root],
        _ => farr(root, "children").iter().filter(|c| fstr(c, "type") == Some("CANVAS")).collect(),
    };
    for p in pages {
        cx.import_page(p);
    }
    // `.fig` internal-only canvases: what the file uses from libraries.
    let library_pages = farr(v, "libraryPages");
    if !library_pages.is_empty() {
        let lib = ensure_library_page(&mut cx.doc);
        let info = ParentInfo { origin: Vec2::ZERO, layout: None };
        for p in library_pages {
            note_internal_canvas_guid(&mut cx.doc, lib, p.get("id").and_then(Value::as_str));
            for c in farr(p, "children") {
                cx.import_node(c, lib, info, 0);
            }
        }
    }
    cx.finish(expand_instances)?;
    restore_lint_ignores(&mut cx.doc, &cx.ids, doc_lint_ignores);
    cx.doc.color_profile = doc_color_profile.unwrap_or_default();
    cx.register_library_assets();
    cx.doc.kind = if crate::board::is_figjam(v) { DocumentKind::Board } else { DocumentKind::Design };
    if cx.doc.kind == DocumentKind::Board {
        // a board draws its own dotted canvas: the pages are transparent over it
        for p in cx.doc.pages.clone() {
            if let Some(NodeKind::Page { background }) = cx.doc.get_mut(p).map(|n| &mut n.kind) {
                background.a = 0.0;
            }
        }
    }
    if !cx.connectors.is_empty() {
        crate::board::link_connector_list(&mut cx.doc, &cx.ids, &cx.connectors);
    } else if cx.has_connectors {
        crate::board::link_connectors(&mut cx.doc, &cx.ids, root);
    }
    cx.link_remote_components(v);
    crate::variables::import_variables_value(&mut cx.doc, v);
    designos_doc::settle_bound_props(&mut cx.doc);
    apply_style_node_values(&mut cx.doc, v.get("styles"));
    cx.doc.style_meta = style_meta(v.get("styles"), &cx.doc);
    let missing_variable_bindings = count_missing_variable_bindings(&cx.doc);
    let report = ImportReport {
        instances_left_unexpanded: cx.unexpanded_instances.len(),
        dropped_variable_bindings: 0,
        dropped_variable_overrides: 0,
        missing_variable_bindings,
        dropped_stored_glyphs: 0,
        ..Default::default()
    };
    cx.install_deferred_hydrator();
    let mut doc = cx.doc;
    // Last, once everything a solve reads is settled and the page loader is in place, as for any later sync.
    designos_doc::record_requested_imported_layouts(&mut doc);
    drop(cx.override_keys);
    drop(cx.ids);
    drop(cx.instances);
    drop(cx.blob_cache);
    drop(cx.path_cache);
    if doc.nodes.len() > 10_000 {
        crate::fig::release_os_memory();
    }
    Ok((doc, report))
}

impl<'a> Ctx<'a> {
    fn import_page_owned(&mut self, mut v: Value) {
        let pid = self.doc.add_page(fstr(&v, "name").unwrap_or("Page"));
        if let Some(src) = fstr(&v, "id") {
            self.ids.insert(src.to_string(), pid);
        }
        let bg = v.get("backgroundColor").and_then(color).unwrap_or(Color::rgb(0xE5, 0xE5, 0xE5));
        if let Some(n) = self.doc.get_mut(pid) {
            n.kind = NodeKind::Page { background: bg.with_alpha(1.0) };
            n.source_id = fstr(&v, "id").map(String::from);
        }
        if let Some(fl) = v.get_mut("flowStartingPoints").map(std::mem::take) {
            self.flow_pages.push((pid, serde_json::json!({ "flowStartingPoints": fl })));
        }
        let guides = parse_guides(&v, None);
        if !guides.is_empty() {
            self.doc.guides.entry(pid).or_default().extend(guides);
        }
        let children: Vec<Value> = v.get_mut("children").and_then(Value::as_array_mut).map(std::mem::take).unwrap_or_default();
        drop(v);
        let info = ParentInfo { origin: Vec2::ZERO, layout: None };
        for c in children {
            self.import_node_owned(c, pid, info, 0);
        }
    }

    fn import_node_owned(&mut self, mut v: Value, parent: NodeId, pinfo: ParentInfo, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        let Some(ty_str) = fstr(&v, "type").map(String::from) else { return };
        let ty = ty_str.as_str();
        if ty == "CANVAS" || ty == "DOCUMENT" {
            return;
        }
        let children: Vec<Value> = v.get_mut("children").and_then(Value::as_array_mut).map(std::mem::take).unwrap_or_default();
        let id = self.doc.alloc_id();
        let (mut node, my_layout) = self.build_node(id, ty, &v, pinfo);
        node.source_id = fstr(&v, "id").map(String::from);
        if let Some(src) = &node.source_id {
            self.ids.insert(src.clone(), id);
        }
        crate::proto::apply_scroll(&mut node, &v);
        if let Some(k) = fstr(&v, "_overrideKey").filter(|k| *k != "4294967295:4294967295") {
            self.override_keys.insert(id, std::sync::Arc::from(k));
        }
        if matches!(node.kind, NodeKind::Component(_) | NodeKind::ComponentSet(_)) {
            // The file's `components` / `componentSets` maps carry the publish key of a component
            // that has no `componentKey` field of its own; keep it the same way.
            let map_key = node.source_id.as_deref().and_then(|s| self.component_keys.get(s)).map(String::as_str);
            if let Some(k) = fstr(&v, "componentKey").or(map_key) {
                node.fig_metadata.entry("componentKey".into()).or_insert_with(|| k.to_string());
                self.library_keys.insert(id, (k.to_string(), fstr(&v, "sourceLibraryKey").map(String::from)));
            }
        }
        let is_instance = matches!(node.kind, NodeKind::Instance { .. });
        let origin = abs_origin(&v).unwrap_or(pinfo.origin);
        let container = node.kind.can_hold_children();
        let is_frame = node.kind.frame_props().is_some();
        if self.doc.insert(parent, node).is_err() {
            self.doc.in_progress.remove(&id);
            return;
        }
        if is_frame {
            let guides = parse_guides(&v, Some(id));
            if let (false, Some(page)) = (guides.is_empty(), self.doc.page_of(id)) {
                self.doc.guides.entry(page).or_default().extend(guides);
            }
        }
        if let Some(raw) = crate::proto::collect(&v) {
            self.proto.push((id, raw));
        }
        if let Some(o) = crate::proto::collect_overlay(&v) {
            if let Some(src) = fstr(&v, "id") {
                self.overlay_props.insert(src.to_string(), o);
            }
        }
        if crate::proto::is_fixed(&v) {
            if let Some(p) = self.doc.get_mut(parent) {
                p.prototype.fixed_children.push(id);
            }
        }
        if is_instance {
            if v.get("preserveRatio").is_some() || v.get("lockAspect").is_some() {
                self.node_lock_fields.insert(id);
            }
            if let Some(cid) = fstr(&v, "componentId") {
                self.instances.push((id, cid.to_string()));
            }
            if let Some(s) = fnum(&v, "_uniformScale").filter(|s| is_uniform_scale(*s)) {
                self.scales.insert(id, s);
            }
            for e in farr(&v, "overrides") {
                if let Some(nid) = fstr(e, "id") {
                    let fields: Vec<String> = farr(e, "overriddenFields").iter().filter_map(|f| f.as_str().map(String::from)).collect();
                    self.rest_overrides.push((id, nid.to_string(), fields));
                }
            }
            let fast_derived = fstr(&v, "id").and_then(|sid| self.fast_derived_map.as_deref_mut().and_then(|m| m.remove(sid))).unwrap_or_default();
            let texts = fstr(&v, "id").and_then(|sid| self.nested_texts.remove(sid)).unwrap_or_default();
            let kept = match v.get_mut("_keptOverrides").map(std::mem::take) {
                Some(Value::String(t)) if !t.is_empty() => Some(t.into_boxed_str()),
                _ => None,
            };
            let own_keys = own_keys_of(v.get("_keptOwnKeys"));
            let ov = Overrides {
                set: take_override_entries(v.get_mut("_overrides")),
                derived: take_override_entries(v.get_mut("_derived")),
                fast_derived,
                texts,
                kept,
                own_keys,
            };
            if !ov.set.is_empty() || !ov.derived.is_empty() || !ov.fast_derived.is_empty() || !ov.texts.is_empty() || ov.kept.is_some() {
                self.overrides.insert(id, ov);
            }
        }
        drop(v);
        if container {
            let info = ParentInfo { origin, layout: my_layout };
            for c in children {
                self.import_node_owned(c, id, info, depth + 1);
            }
        }
    }

    fn import_page(&mut self, v: &'a Value) {
        let pid = self.doc.add_page(fstr(v, "name").unwrap_or("Page"));
        if let Some(src) = fstr(v, "id") {
            self.ids.insert(src.to_string(), pid);
        }
        let bg = v.get("backgroundColor").and_then(color).unwrap_or(Color::rgb(0xE5, 0xE5, 0xE5));
        if let Some(n) = self.doc.get_mut(pid) {
            n.kind = NodeKind::Page { background: bg.with_alpha(1.0) };
            n.source_id = fstr(v, "id").map(String::from);
        }
        if let Some(fl) = v.get("flowStartingPoints") {
            self.flow_pages.push((pid, serde_json::json!({ "flowStartingPoints": fl })));
        }
        let guides = parse_guides(v, None);
        if !guides.is_empty() {
            self.doc.guides.entry(pid).or_default().extend(guides);
        }
        let info = ParentInfo { origin: Vec2::ZERO, layout: None };
        for c in farr(v, "children") {
            self.import_node(c, pid, info, 0);
        }
    }

    fn import_node(&mut self, v: &'a Value, parent: NodeId, pinfo: ParentInfo, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        let Some(ty) = fstr(v, "type") else { return };
        if ty == "CANVAS" || ty == "DOCUMENT" {
            return;
        }
        let id = self.doc.alloc_id();
        let (mut node, my_layout) = self.build_node(id, ty, v, pinfo);
        node.source_id = fstr(v, "id").map(String::from);
        if let Some(src) = &node.source_id {
            self.ids.insert(src.clone(), id);
        }
        crate::proto::apply_scroll(&mut node, v);
        if let Some(k) = fstr(v, "_overrideKey").filter(|k| *k != "4294967295:4294967295") {
            self.override_keys.insert(id, std::sync::Arc::from(k));
        }
        if matches!(node.kind, NodeKind::Component(_) | NodeKind::ComponentSet(_)) {
            // The file's `components` / `componentSets` maps carry the publish key of a component
            // that has no `componentKey` field of its own; keep it the same way.
            let map_key = node.source_id.as_deref().and_then(|s| self.component_keys.get(s)).map(String::as_str);
            if let Some(k) = fstr(v, "componentKey").or(map_key) {
                node.fig_metadata.entry("componentKey".into()).or_insert_with(|| k.to_string());
                self.library_keys.insert(id, (k.to_string(), fstr(v, "sourceLibraryKey").map(String::from)));
            }
        }
        let is_instance = matches!(node.kind, NodeKind::Instance { .. });
        let origin = abs_origin(v).unwrap_or(pinfo.origin);
        let container = node.kind.can_hold_children();
        let is_frame = node.kind.frame_props().is_some();
        if self.doc.insert(parent, node).is_err() {
            self.doc.in_progress.remove(&id);
            return;
        }
        if is_frame {
            let guides = parse_guides(v, Some(id));
            if let (false, Some(page)) = (guides.is_empty(), self.doc.page_of(id)) {
                self.doc.guides.entry(page).or_default().extend(guides);
            }
        }
        if let Some(raw) = crate::proto::collect(v) {
            self.proto.push((id, raw));
        }
        if let Some(o) = crate::proto::collect_overlay(v) {
            if let Some(src) = fstr(v, "id") {
                self.overlay_props.insert(src.to_string(), o);
            }
        }
        if crate::proto::is_fixed(v) {
            if let Some(p) = self.doc.get_mut(parent) {
                p.prototype.fixed_children.push(id);
            }
        }
        if is_instance {
            if v.get("preserveRatio").is_some() || v.get("lockAspect").is_some() {
                self.node_lock_fields.insert(id);
            }
            if let Some(cid) = fstr(v, "componentId") {
                self.instances.push((id, cid.to_string()));
            }
            if let Some(s) = fnum(v, "_uniformScale").filter(|s| is_uniform_scale(*s)) {
                self.scales.insert(id, s);
            }
            for e in farr(v, "overrides") {
                if let Some(nid) = fstr(e, "id") {
                    let fields: Vec<String> = farr(e, "overriddenFields").iter().filter_map(|f| f.as_str().map(String::from)).collect();
                    self.rest_overrides.push((id, nid.to_string(), fields));
                }
            }
            let fast_derived = fstr(v, "id").and_then(|sid| self.fast_derived_map.as_deref_mut().and_then(|m| m.remove(sid))).unwrap_or_default();
            let texts = fstr(v, "id").and_then(|sid| self.nested_texts.remove(sid)).unwrap_or_default();
            let kept = v.get("_keptOverrides").and_then(Value::as_str).filter(|t| !t.is_empty()).map(Box::from);
            let own_keys = own_keys_of(v.get("_keptOwnKeys"));
            let ov = Overrides {
                set: parse_override_entries(v.get("_overrides")),
                derived: parse_override_entries(v.get("_derived")),
                fast_derived,
                texts,
                kept,
                own_keys,
            };
            if !ov.set.is_empty() || !ov.derived.is_empty() || !ov.fast_derived.is_empty() || !ov.texts.is_empty() || ov.kept.is_some() {
                self.overrides.insert(id, ov);
            }
        }
        if container {
            let info = ParentInfo { origin, layout: my_layout };
            for c in farr(v, "children") {
                self.import_node(c, id, info, depth + 1);
            }
        }
    }

    /// Returns the node and, for auto-layout frames, its direction.
    fn build_node(&mut self, id: NodeId, ty: &str, v: &Value, pinfo: ParentInfo) -> (Node, Option<LayoutDirection>) {
        let frame = || frame_props(v);
        let studio_carrier = matches!(ty, "VECTOR" | "GROUP").then(|| parse_studio_connector_carrier(v)).flatten();
        let skip_geo = studio_carrier.is_some()
            || ty == "TEXT"
            || (self.large_file && matches!(ty, "FRAME" | "COMPONENT" | "COMPONENT_SET" | "INSTANCE" | "SECTION" | "RECTANGLE"));
        // Text outlines (glyph paths) are not stored; the renderer lays text out itself.
        let mut fill_geo = (!skip_geo)
            .then(|| parse_geometry_cached(farr(v, "fillGeometry"), &mut self.path_cache, &mut self.blob_cache, self.blobs))
            .filter(|g| !g.is_empty());
        let stroke_geo = (!skip_geo)
            .then(|| parse_geometry_cached(farr(v, "strokeGeometry"), &mut self.path_cache, &mut self.blob_cache, self.blobs))
            .filter(|g| !g.is_empty());
        let kind = if let Some(carrier) = &studio_carrier {
            self.has_connectors = true;
            self.connectors.push((id, carrier.start_node_id.clone(), carrier.end_node_id.clone()));
            let mut props = carrier.props.clone();
            if self.keep_unknown_keys {
                props.extra.extend(crate::rest_import::node_extra(v, ty).into_iter().filter(|(k, _)| !crate::board::connector_native_names().contains(k)));
            }
            NodeKind::Connector(props)
        } else {
            match ty {
                "FRAME" => NodeKind::Frame(frame()),
                "GROUP" => NodeKind::Group,
                "SECTION" => NodeKind::Section,
                "STICKY" | "SHAPE_WITH_TEXT" | "STAMP" | "CONNECTOR" => {
                    if ty == "CONNECTOR" {
                        self.has_connectors = true;
                        let ep_id = |key: &str| {
                            v.get(key)
                                .filter(|e| !matches!(fstr(e, "magnet"), Some("NONE" | "ABSOLUTE")))
                                .and_then(|e| fstr(e, "endpointNodeId"))
                                .map(String::from)
                        };
                        self.connectors.push((id, ep_id("connectorStart"), ep_id("connectorEnd")));
                    }
                    crate::board::kind_from_json(ty, v, pinfo.origin, self.keep_unknown_keys).unwrap_or(NodeKind::Unknown { type_name: ty.to_string() })
                }
                "COMPONENT" => NodeKind::Component(frame()),
                "COMPONENT_SET" => NodeKind::ComponentSet(frame()),
                "INSTANCE" => NodeKind::Instance {
                    frame: frame(),
                    component: None,
                    component_key: fstr(v, "componentId")
                        .and_then(|c| self.component_keys.get(c).cloned())
                        .or_else(|| fstr(v, "componentKey").map(String::from)),
                },
                "RECTANGLE" => NodeKind::Rectangle,
                "ELLIPSE" => {
                    let a = v.get("arcData");
                    let d = ArcData::default();
                    NodeKind::Ellipse(ArcData {
                        start: a.and_then(|a| fnum(a, "startingAngle")).unwrap_or(d.start),
                        end: a.and_then(|a| fnum(a, "endingAngle")).unwrap_or(d.end),
                        inner_radius: a.and_then(|a| fnum(a, "innerRadius")).unwrap_or(0.0),
                    })
                }
                "LINE" => NodeKind::Line,
                "REGULAR_POLYGON" => NodeKind::Polygon { count: v.get("pointCount").and_then(Value::as_u64).unwrap_or(3).clamp(3, 1000) as u32 },
                "STAR" => NodeKind::Star {
                    count: v.get("pointCount").and_then(Value::as_u64).unwrap_or(5).clamp(3, 1000) as u32,
                    inner_ratio: fnum(v, "starInnerRadius").unwrap_or(0.382),
                },
                "VECTOR" | "BRUSH" => {
                    // an editable network when the file carries one; Figma's own outline stays the rendered geometry
                    let network = v.get("vectorNetwork").and_then(crate::vecnet::network_from_json).filter(|n| !n.vertices.is_empty());
                    let paths = if self.large_file && network.is_none() {
                        fill_geo.take().or_else(|| stroke_geo.clone()).unwrap_or_default()
                    } else {
                        fill_geo.clone().or_else(|| stroke_geo.clone()).or_else(|| network.as_ref().map(|n| n.to_paths())).unwrap_or_default()
                    };
                    NodeKind::Vector { paths, network }
                }
                "TEXT" => {
                    let (props, sids) = text_props_with_run_sids(v);
                    if !sids.is_empty() {
                        self.text_run_sids.insert(id, sids);
                    }
                    NodeKind::Text(props)
                }
                "BOOLEAN_OPERATION" => NodeKind::BooleanOp(match fstr(v, "booleanOperation") {
                    Some("SUBTRACT") => BooleanOp::Subtract,
                    Some("INTERSECT") => BooleanOp::Intersect,
                    Some("EXCLUDE") => BooleanOp::Exclude,
                    _ => BooleanOp::Union,
                }),
                other => NodeKind::Unknown { type_name: other.to_string() },
            }
        };
        let is_text = matches!(kind, NodeKind::Text(_));
        let my_layout = kind.frame_props().and_then(|f| f.auto_layout.as_ref()).map(|a| a.direction);
        let default_blend = if matches!(kind, NodeKind::Rectangle | NodeKind::Ellipse(_) | NodeKind::Line | NodeKind::Vector { .. } | NodeKind::Text(_)) {
            BlendMode::Normal
        } else {
            BlendMode::PassThrough
        };
        let mut n = Node::new(id, kind);
        if let Some(s) = fstr(v, "name") {
            n.name = s.to_string();
        }
        n.visible = fbool(v, "visible").unwrap_or(true);
        n.locked = fbool(v, "locked").unwrap_or(false);
        n.lock_aspect = fbool(v, "preserveRatio").or_else(|| fbool(v, "lockAspect")).unwrap_or(false);
        n.opacity = fnum(v, "opacity").unwrap_or(1.0);
        n.variables = crate::variables::parse_node_variables(v);
        n.blend = fstr(v, "blendMode").map(blend).unwrap_or(default_blend);
        n.is_mask = fbool(v, "isMask").unwrap_or(false);
        if let Some(mt) = fstr(v, "maskType").and_then(parse_mask_type) {
            n.mask_type = mt;
        } else if fbool(v, "isMaskOutline") == Some(true) {
            n.mask_type = MaskType::Vector;
        }
        if let Some(hl) = fstr(v, "hyperlink").filter(|s| !s.is_empty()) {
            n.hyperlink = Some(hl.to_string());
        }
        if let Some(pd) = v.get("pluginData").and_then(Value::as_object) {
            for (k, val) in pd {
                if let Some(s) = val.as_str() {
                    if k == "designos-studio:field:studioConnector" || k == "field:studioConnector" {
                        continue;
                    }
                    if k == "designos:in_progress" || k == "in_progress" {
                        if let Ok(ip) = serde_json::from_str::<InProgress>(s) {
                            self.doc.in_progress.insert(id, ip);
                            continue;
                        }
                    }
                    n.plugin_data.insert(k.clone(), s.to_string());
                }
            }
        }
        if let Some(desc) = fstr(v, "symbolDescription").or_else(|| fstr(v, "description")).filter(|s| !s.is_empty()) {
            n.component.description = desc.to_string();
        }
        if let Some(bub) = fbool(v, "propsAreBubbled") {
            n.component.expose_nested_instances = bub;
        }
        if let Some(lvl) = v.get("overrideLevel").and_then(Value::as_i64) {
            n.component.override_level = Some(lvl as i32);
        }
        // The bound variant properties picked by hand on a top-level instance (a carrier entry of the node).
        if let Some(names) = v.get("variantPicks").and_then(Value::as_array) {
            n.component.variant_picks = names.iter().filter_map(Value::as_str).map(String::from).collect();
        }
        n.component.is_slot = fbool(v, "isSlot").unwrap_or(false);
        n.component.is_slot_content = fbool(v, "isSlotContent").unwrap_or(false);
        n.component.slot_content_id = fstr(v, "slotContentId").filter(|s| !s.is_empty()).map(String::from);
        if let Some(ds) = fstr(v, "detachedSymbolId").filter(|s| !s.is_empty()) {
            n.detached_symbol_id = Some(ds.to_string());
            n.component.detached_symbol_id = Some(ds.to_string());
        }
        if let Some(fm) = v.get("figMetadata").and_then(Value::as_object) {
            for (k, val) in fm {
                if let Some(s) = val.as_str() {
                    n.fig_metadata.insert(k.clone(), s.to_string());
                }
            }
        }
        if let Some(mv) = v.get("motion") {
            if let Ok(motion) = serde_json::from_value::<designos_doc::NodeMotion>(mv.clone()) {
                if !motion.is_empty() {
                    n.motion = Some(Box::new(motion));
                }
            }
        }
        if ty == "BRUSH" {
            let bt = fstr(v, "brushType").unwrap_or("STRETCH").to_string();
            n.fig_metadata.entry("brushType".into()).or_insert(bt);
        } else if let Some(bt) = fstr(v, "brushType").filter(|s| !s.is_empty()) {
            n.fig_metadata.insert("brushType".into(), bt.to_string());
        }
        if ty == "SHAPE_WITH_TEXT" {
            if let Some(swt) = fstr(v, "shapeWithTextType").or_else(|| fstr(v, "shapeType")).filter(|s| !s.is_empty()) {
                n.fig_metadata.entry("shapeWithTextType".into()).or_insert_with(|| swt.to_string());
            }
        }
        n.export_settings = parse_export_settings(v);
        n.dev = crate::dev::parse_dev(v);
        n.fill_geometry = fill_geo;
        n.stroke_geometry = stroke_geo;

        // Placement.
        let bbox = v.get("absoluteBoundingBox");
        n.transform = match v.get("relativeTransform").and_then(parse_transform) {
            Some(t) => t,
            None => match bbox {
                Some(b) => Affine::translate(fnum(b, "x").unwrap_or(0.0) - pinfo.origin.x, fnum(b, "y").unwrap_or(0.0) - pinfo.origin.y),
                None => Affine::IDENTITY,
            },
        };
        n.size = v.get("size").and_then(vec2).or_else(|| bbox.and_then(|b| Some(Vec2::new(fnum(b, "width")?, fnum(b, "height")?)))).unwrap_or(Vec2::ZERO);
        // A carried connector keeps its unknown keys on its props, once.
        if self.keep_unknown_keys && !matches!(n.kind, NodeKind::Connector(_)) {
            n.extra = node_extra(v, ty);
        }

        // Paint & stroke.
        let fills = parse_paints(v.get("fills"));
        // Text keeps its color in `TextStyle::fills` (set by `text_props`).
        if !is_text {
            n.fills = fills;
        }
        n.stroke.paints = parse_paints(v.get("strokes"));
        if let Some(w) = fnum(v, "strokeWeight") {
            n.stroke.weight = w;
        }
        if let Some(i) = v.get("individualStrokeWeights") {
            let g = |k: &str| fnum(i, k).unwrap_or(0.0);
            n.stroke.side_weights = Some([g("top"), g("right"), g("bottom"), g("left")]);
        }
        n.stroke.align = match fstr(v, "strokeAlign") {
            Some("CENTER") => StrokeAlign::Center,
            Some("OUTSIDE") => StrokeAlign::Outside,
            _ => StrokeAlign::Inside,
        };
        n.stroke.cap = fstr(v, "strokeCap").and_then(crate::vecnet::cap_from).unwrap_or(StrokeCap::None);
        if matches!(ty, "VECTOR" | "BRUSH" | "LINE") && studio_carrier.is_none() {
            if let Some((cap, site)) = unmodelled_stroke_cap(v) {
                if let std::collections::btree_map::Entry::Vacant(recorded) = n.fig_metadata.entry("strokeCap".into()) {
                    recorded.insert(cap.to_string());
                    n.fig_metadata.insert(STROKE_CAP_SITE_KEY.into(), site.encode());
                }
            }
        }
        n.stroke.join = match fstr(v, "strokeJoin") {
            Some("BEVEL") => StrokeJoin::Bevel,
            Some("ROUND") => StrokeJoin::Round,
            _ => StrokeJoin::Miter,
        };
        if let Some(l) = fnum(v, "strokeMiterLimit") {
            n.stroke.miter_limit = l;
        } else if let Some(deg) = fnum(v, "strokeMiterAngle") {
            let s = (deg.to_radians() / 2.0).sin();
            if s > 1e-4 {
                n.stroke.miter_limit = 1.0 / s;
            }
        }
        n.stroke.dashes = farr(v, "strokeDashes").iter().filter_map(num).collect();
        n.effects = farr(v, "effects").iter().filter_map(parse_effect).collect();

        // Corners.
        if let Some(r) = v.get("rectangleCornerRadii").and_then(Value::as_array).filter(|a| a.len() == 4) {
            for (i, x) in r.iter().enumerate() {
                n.corner_radii[i] = num(x).unwrap_or(0.0);
            }
        } else if let Some(r) = fnum(v, "cornerRadius") {
            n.corner_radii = [r; 4];
        }
        n.corner_smoothing = fnum(v, "cornerSmoothing").unwrap_or(0.0);

        // Constraints.
        if let Some(c) = v.get("constraints") {
            n.constraints = Constraints {
                horizontal: match fstr(c, "horizontal") {
                    Some("RIGHT") => Constraint::Max,
                    Some("CENTER") => Constraint::Center,
                    Some("LEFT_RIGHT") => Constraint::Stretch,
                    Some("SCALE") => Constraint::Scale,
                    _ => Constraint::Min,
                },
                vertical: match fstr(c, "vertical") {
                    Some("BOTTOM") => Constraint::Max,
                    Some("CENTER") => Constraint::Center,
                    Some("TOP_BOTTOM") => Constraint::Stretch,
                    Some("SCALE") => Constraint::Scale,
                    _ => Constraint::Min,
                },
            };
        }

        n.layout_child = layout_child(v, pinfo.layout, &n.kind);
        if let Some(g) = fstr(v, "_gridColumnAnchorGuid") {
            self.col_anchor_guids.insert(id, g.to_string());
        }
        if let Some(g) = fstr(v, "_gridRowAnchorGuid") {
            self.row_anchor_guids.insert(id, g.to_string());
        }
        let col_tracks: Vec<String> = farr(v, "_gridColumnTrackIds").iter().filter_map(|x| x.as_str().map(String::from)).collect();
        if !col_tracks.is_empty() {
            self.grid_col_track_ids.insert(id, col_tracks);
        }
        let row_tracks: Vec<String> = farr(v, "_gridRowTrackIds").iter().filter_map(|x| x.as_str().map(String::from)).collect();
        if !row_tracks.is_empty() {
            self.grid_row_track_ids.insert(id, row_tracks);
        }
        if fstr(v, "layoutMode") == Some("NONE") {
            self.no_auto_layout.insert(id);
            if ty == "INSTANCE" {
                n.component.overrides.insert(OverrideField::Layout);
                n.component.layout_cleared = true;
            }
        }

        // Style references and library style definitions.
        if let Some(styles) = v.get("styles").and_then(Value::as_object) {
            for (k, sid) in styles {
                let Some(sid) = sid.as_str() else { continue };
                let key = match k.as_str() {
                    "fills" | "fill" => "fill",
                    "strokes" | "stroke" => "stroke",
                    "text" => "text",
                    "effect" | "effects" => "effect",
                    "grid" | "grids" => "grid",
                    "animation" | "animations" => "animation",
                    other => other,
                };
                n.style_refs.insert(key.to_string(), sid.to_string());
                if sid.starts_with("key:") || self.doc.styles.contains_key(sid) {
                    continue;
                }
                let def = match key {
                    "fill" => Some(Style::Fill(match &n.kind {
                        NodeKind::Text(t) => t.style.fills.clone(),
                        _ => n.fills.clone(),
                    })),
                    "stroke" => Some(Style::Fill(n.stroke.paints.clone())),
                    "text" => match &n.kind {
                        NodeKind::Text(t) => {
                            // Alignment belongs to the text layer, not the
                            // shared style. A style inferred from its first
                            // consumer must use the style defaults here too;
                            // otherwise a .fig round trip reintroduces the
                            // consumer's alignment into the style.
                            let mut style = t.style.clone();
                            style.align_h = TextAlignH::Left;
                            style.align_v = TextAlignV::Top;
                            Some(Style::Text(style))
                        }
                        _ => None,
                    },
                    "effect" => Some(Style::Effect(n.effects.clone())),
                    "grid" => n.kind.frame_props().map(|f| Style::Grid(f.grids.clone())),
                    "animation" => Some(Style::Animation(n.motion.as_deref().map(|m| m.timelines.clone()).unwrap_or_default())),
                    _ => None,
                };
                if let Some(d) = def {
                    self.doc.styles.insert(sid.to_string(), d);
                }
            }
        }
        self.parse_component_props(&mut n, v);
        if let Some(carrier) = studio_carrier {
            n.fills.clear();
            n.fill_geometry = None;
            n.drop_stroke_outline();
            n.stroke.weight = carrier.stroke_weight;
            if !carrier.stroke_paints.is_empty() {
                n.stroke.paints = carrier.stroke_paints;
            }
            if !carrier.stroke_dashes.is_empty() {
                n.stroke.dashes = carrier.stroke_dashes;
            }
            if let Some(join) = carrier.stroke_join {
                n.stroke.join = join;
            }
        }
        crate::board::finish_node(&mut n);
        n.stamp_stroke_geometry();
        (n, my_layout)
    }

    /// `componentPropertyDefinitions` / `componentProperties` /
    /// `componentPropertyReferences` -> `props` / `values` / `bindings`.
    fn parse_component_props(&mut self, n: &mut Node, v: &Value) {
        let id = n.id;
        if let Some(defs) = v.get("componentPropertyDefinitions").and_then(Value::as_object) {
            for (key, d) in defs {
                let name = prop_name(key);
                let dv = d.get("defaultValue");
                let text = || dv.and_then(Value::as_str).unwrap_or("").to_string();
                let extract_prefs = |d: &Value| -> Vec<String> {
                    let mut out = Vec::new();
                    if let Some(pv) = d.get("preferredValues") {
                        if pv.is_object() {
                            for entry in farr(pv, "instanceSwapValues") {
                                if let Some(k) = fstr(entry, "key") {
                                    out.push(k.to_string());
                                }
                            }
                            for s in farr(pv, "stringValues") {
                                if let Some(k) = s.as_str() {
                                    out.push(k.to_string());
                                }
                            }
                        } else {
                            for p in farr(d, "preferredValues") {
                                if let Some(ps) = p.as_str().or_else(|| fstr(p, "key")) {
                                    out.push(ps.to_string());
                                }
                            }
                        }
                    }
                    out
                };
                let (kind, default) = match fstr(d, "type") {
                    Some("BOOLEAN") => (PropKind::Boolean, PropValue::Bool(dv.and_then(Value::as_bool).unwrap_or(true))),
                    Some("TEXT") => (PropKind::Text, PropValue::Text(text())),
                    Some("VARIANT") => (
                        PropKind::Variant { options: farr(d, "variantOptions").iter().filter_map(|o| o.as_str().map(String::from)).collect() },
                        PropValue::Variant(text()),
                    ),
                    Some("INSTANCE_SWAP") => {
                        self.pending_swaps.push((id, name.clone(), text(), true));
                        for ps in extract_prefs(d) {
                            self.pending_swaps.push((id, name.clone(), format!("PREF:{ps}"), true));
                        }
                        (PropKind::InstanceSwap { preferred: Vec::new() }, PropValue::Instance(NodeId(0)))
                    }
                    Some("SLOT") => {
                        if let Some(cfg) = d.get("slotPropConfig").and_then(Value::as_object) {
                            let opt_u32 = |k: &str| cfg.get(k).and_then(Value::as_u64).map(|x| x.min(u64::from(u32::MAX)) as u32);
                            let extra = cfg
                                .iter()
                                .filter(|(k, _)| {
                                    !matches!(
                                        k.as_str(),
                                        "stretchChildOnInsert" | "displayByDefault" | "minChildren" | "maxChildren" | "allowPreferredValuesOnly"
                                    )
                                })
                                .map(|(k, v)| (k.clone(), v.clone()))
                                .collect();
                            n.component.slot_configs.insert(
                                name.clone(),
                                SlotPropConfig {
                                    stretch_child_on_insert: cfg.get("stretchChildOnInsert").and_then(Value::as_bool),
                                    display_by_default: cfg.get("displayByDefault").and_then(Value::as_bool),
                                    min_children: opt_u32("minChildren"),
                                    max_children: opt_u32("maxChildren"),
                                    allow_preferred_values_only: cfg.get("allowPreferredValuesOnly").and_then(Value::as_bool),
                                    preferred: Vec::new(),
                                    empty_config_written: cfg.is_empty(),
                                    extra,
                                },
                            );
                        }
                        for ps in extract_prefs(d) {
                            self.pending_swaps.push((id, name.clone(), format!("SLOTPREF:{ps}"), true));
                        }
                        if let Some(scid) = fstr(d, "slotContentId").filter(|s| !s.is_empty()) {
                            n.component.slot_content_ids.insert(name.clone(), scid.to_string());
                        }
                        (PropKind::Slot, PropValue::Slot(Vec::new()))
                    }
                    _ => continue,
                };
                if matches!(kind, PropKind::Boolean | PropKind::Text | PropKind::Variant { .. }) {
                    let alias = d.get("boundVariables").and_then(|b| b.get("defaultValue"));
                    if let Some(var) = alias.and_then(|a| fstr(a, "id")).filter(|s| !s.is_empty()) {
                        n.component.prop_default_variables.insert(name.clone(), var.to_string());
                    }
                }
                n.component.props.push(ComponentPropDef { name, kind, default });
            }
        }
        if let Some(vals) = v.get("componentProperties").and_then(Value::as_object) {
            for (key, d) in vals {
                let name = prop_name(key);
                let val = d.get("value");
                let text = || val.and_then(Value::as_str).unwrap_or("").to_string();
                let pv = match fstr(d, "type") {
                    Some("BOOLEAN") => PropValue::Bool(val.and_then(Value::as_bool).unwrap_or(true)),
                    Some("TEXT") => PropValue::Text(text()),
                    Some("VARIANT") => PropValue::Variant(text()),
                    Some("INSTANCE_SWAP") => {
                        self.pending_swaps.push((id, name.clone(), text(), false));
                        PropValue::Instance(NodeId(0))
                    }
                    Some("SLOT") => {
                        if let Some(scid) = fstr(d, "slotContentId").filter(|s| !s.is_empty()) {
                            n.component.slot_content_ids.insert(name.clone(), scid.to_string());
                        }
                        if val.is_some() {
                            let s = text();
                            self.pending_swaps.push((id, name.clone(), format!("SLOT:{s}"), false));
                            PropValue::Slot(Vec::new())
                        } else {
                            continue;
                        }
                    }
                    _ => continue,
                };
                // REST `boundVariables.value`: the variable the property follows. An assignment that holds only
                // the alias leaves its value to the variable (see `settle_bound_props`).
                let bound = d.get("boundVariables").and_then(|b| b.get("value")).and_then(|a| fstr(a, "id"));
                if let Some(var) = bound.filter(|_| matches!(fstr(d, "type"), Some("BOOLEAN" | "TEXT" | "VARIANT"))) {
                    n.variables.bindings.insert(designos_doc::prop_binding_key(&name), var.to_string());
                    if val.is_none() {
                        continue;
                    }
                }
                n.component.values.insert(name, pv);
            }
        }
        if let Some(refs) = v.get("componentPropertyReferences").and_then(Value::as_object) {
            for (k, p) in refs {
                let field = match k.as_str() {
                    "visible" => OverrideField::Visible,
                    "characters" => OverrideField::Characters,
                    "mainComponent" => OverrideField::MainComponent,
                    "slotContent" => OverrideField::SlotContent,
                    _ => continue,
                };
                if let Some(p) = p.as_str() {
                    n.component.bindings.insert(field, prop_name(p));
                }
            }
        }
        if let Some(vspecs) = v.get("variantPropSpecs") {
            if let Some(obj) = vspecs.as_object() {
                for (k, val) in obj {
                    if let Some(s) = val.as_str() {
                        n.component.variant_props.insert(k.clone(), s.to_string());
                    }
                }
            } else if let Some(arr) = vspecs.as_array() {
                for s in arr {
                    let Some(val) = fstr(s, "value") else { continue };
                    let Some(k) = fstr(s, "propertyName").or_else(|| fstr(s, "name")) else { continue };
                    n.component.variant_props.insert(k.to_string(), val.to_string());
                }
            }
        }
    }

    fn finish(&mut self, expand_instances: bool) -> Result<(), FigError> {
        let wires: HashMap<NodeId, std::sync::Arc<[u8]>> =
            std::mem::take(&mut self.text_wires).into_iter().filter_map(|(guid, wire)| Some((*self.ids.get(&guid)?, wire))).collect();
        crate::stored_text_import::attach(&mut self.doc, self.blobs, &self.text_run_sids, wires);
        let links = std::mem::take(&mut self.instances);
        let mut targets: BTreeMap<NodeId, NodeId> = BTreeMap::new();
        for (inst, cid) in links {
            let Some(&comp) = self.ids.get(&cid) else {
                self.unresolved.push((inst, cid));
                continue;
            };
            if let Some(NodeKind::Instance { component, .. }) = self.doc.get_mut(inst).map(|n| &mut n.kind) {
                *component = Some(comp);
            }
            targets.insert(inst, comp);
        }
        self.link_sources(&targets);
        self.resolve_swaps();
        if !expand_instances {
            self.apply_rest_overrides();
            self.mark_custom_instance_slots();
            self.resolve_proto();
            return Ok(());
        }
        // Clone ids are handed out sequentially above every imported id, in
        // instance order, so the same input always yields the same ids.
        let max_id = self.doc.nodes.keys().next_back().map(|k| k.0).unwrap_or(0);
        self.next_clone = max_id.checked_add(1).ok_or_else(|| FigError::Format("node id space exhausted".into()))?;
        self.has_instance_swap_values = self.doc.nodes.values().any(|n| n.component.values.values().any(|v| matches!(v, PropValue::Instance(t) if t.0 != 0)));
        let mut done = BTreeSet::new();
        let defer_inactive = self.large_file && self.doc.nodes.len() > 25_000 && self.doc.pages.len() > 2;
        if defer_inactive {
            let mut node_page: HashMap<NodeId, NodeId> = HashMap::with_capacity(self.doc.nodes.len());
            let mut page_counts: HashMap<NodeId, usize> = HashMap::with_capacity(self.doc.pages.len() + 1);
            let mut stack = Vec::new();
            for &pid in self.doc.pages.iter().chain(self.doc.library_page.iter()) {
                stack.push(pid);
                let mut cnt = 0usize;
                while let Some(nid) = stack.pop() {
                    node_page.insert(nid, pid);
                    cnt += 1;
                    if let Some(n) = self.doc.get(nid) {
                        stack.extend(n.children.iter().copied());
                    }
                }
                page_counts.insert(pid, cnt);
            }
            let mut initial_pages: HashSet<NodeId> = HashSet::new();
            if let Some(&first_p) = self.doc.pages.first() {
                initial_pages.insert(first_p);
            }
            if let Some(&non_empty_p) = self.doc.pages.iter().find(|&&p| page_counts.get(&p).copied().unwrap_or(0) >= 50) {
                initial_pages.insert(non_empty_p);
            }
            if let Some(&largest_p) = self.doc.pages.iter().max_by_key(|&&p| page_counts.get(&p).copied().unwrap_or(0)) {
                initial_pages.insert(largest_p);
            }
            if let Some(lp) = self.doc.library_page {
                initial_pages.insert(lp);
            }
            let all_comps: BTreeSet<NodeId> = targets.values().copied().collect();
            for comp in all_comps {
                self.expand_nested(comp, &targets, &mut done)?;
            }
            let mut pending_by_page: HashMap<NodeId, Vec<NodeId>> = HashMap::new();
            let order: Vec<NodeId> = targets.keys().copied().collect();
            for inst in order {
                if done.contains(&inst) {
                    continue;
                }
                match node_page.get(&inst).copied() {
                    Some(p) if !initial_pages.contains(&p) && !self.budget_exhausted && self.cloned_nodes < self.clone_budget_total => {
                        pending_by_page.entry(p).or_default().push(inst);
                    }
                    _ => {
                        self.expand_rec(inst, &targets, &mut done)?;
                    }
                }
            }
            let pending_exceeds_budget = if self.budget_exhausted || self.cloned_nodes >= self.clone_budget_total {
                true
            } else if pending_by_page.is_empty() {
                false
            } else {
                let mut comp_sizes: HashMap<NodeId, usize> = HashMap::new();
                let mut pending_clones = 0usize;
                for insts in pending_by_page.values() {
                    for &inst in insts {
                        if let Some(&comp) = targets.get(&inst) {
                            let sz = self.component_clone_count(comp, &mut comp_sizes);
                            pending_clones = pending_clones.saturating_add(sz);
                        }
                        for swap_comp in self.swap_target_components(inst) {
                            let sz = self.component_clone_count(swap_comp, &mut comp_sizes);
                            pending_clones = pending_clones.saturating_add(sz);
                        }
                    }
                }
                self.cloned_nodes.saturating_add(pending_clones) > self.clone_budget_total || self.next_clone.checked_add(pending_clones as u64).is_none()
            };
            if pending_exceeds_budget {
                let mut deferred: Vec<NodeId> = pending_by_page.drain().flat_map(|(_, v)| v).collect();
                deferred.sort();
                for inst in deferred {
                    self.expand_rec(inst, &targets, &mut done)?;
                }
            }
            let rest: Vec<NodeId> = self.overrides.keys().copied().filter(|i| !done.contains(i)).collect();
            for inst in rest {
                match node_page.get(&inst).copied() {
                    Some(p)
                        if !initial_pages.contains(&p) && !pending_exceeds_budget && !self.budget_exhausted && self.cloned_nodes < self.clone_budget_total =>
                    {
                        let list = pending_by_page.entry(p).or_default();
                        if !list.contains(&inst) {
                            list.push(inst);
                        }
                    }
                    _ => {
                        self.apply_overrides(inst, &targets, &mut done)?;
                    }
                }
            }
            if !pending_by_page.is_empty() {
                self.deferred_pending = Some((pending_by_page, initial_pages, targets, done));
            }
        } else {
            let order: Vec<NodeId> = targets.keys().copied().collect();
            for inst in order {
                self.expand_rec(inst, &targets, &mut done)?;
            }
            // Instances whose component is unknown still honour their own overrides.
            let rest: Vec<NodeId> = self.overrides.keys().copied().filter(|i| !done.contains(i)).collect();
            for inst in rest {
                self.apply_overrides(inst, &targets, &mut done)?;
            }
        }
        if self.next_clone > 1 {
            self.doc.reserve_ids(NodeId(self.next_clone - 1));
        }
        self.apply_rest_overrides();
        self.mark_custom_instance_slots();
        self.resolve_proto();
        Ok(())
    }

    fn component_clone_count(&self, comp: NodeId, cache: &mut HashMap<NodeId, usize>) -> usize {
        if let Some(&cached) = cache.get(&comp) {
            return cached;
        }
        let mut count = 0usize;
        let mut stack: Vec<NodeId> = self.doc.get(comp).map(|n| n.children.iter().rev().copied().collect()).unwrap_or_default();
        while let Some(id) = stack.pop() {
            if count >= PER_INSTANCE_CLONE_BUDGET {
                break;
            }
            let Some(n) = self.doc.get(id) else { continue };
            count += 1;
            if n.kind.is_container() {
                stack.extend(n.children.iter().rev().copied());
            }
        }
        cache.insert(comp, count);
        count
    }

    fn install_deferred_hydrator(&mut self) {
        let Some((pending_by_page, hydrated_pages, targets, done)) = self.deferred_pending.take() else {
            return;
        };
        if pending_by_page.is_empty() {
            return;
        }
        for ov in self.overrides.values() {
            for d in &ov.fast_derived {
                for &(idx, odd) in d.fill_geometry.iter().chain(d.stroke_geometry.iter()).flatten() {
                    if !self.blob_cache.contains_key(&(idx, odd)) {
                        if let Some(blob) = self.blobs.get(idx) {
                            let parsed = crate::fig::commands_blob_to_path(blob, odd);
                            if !parsed.cmds.is_empty() {
                                self.blob_cache.insert((idx, odd), parsed);
                            }
                        }
                    }
                }
            }
            for e in ov.set.iter().chain(ov.derived.iter()) {
                for k in ["fillGeometry", "strokeGeometry"] {
                    let arr = farr(&e.set, k);
                    if !arr.is_empty() {
                        let _ = parse_geometry_cached(arr, &mut self.path_cache, &mut self.blob_cache, self.blobs);
                    }
                }
            }
        }
        let mut self_digests: HashMap<NodeId, BTreeMap<OverrideField, u64>> = HashMap::new();
        let mut layout_snapshots = crate::instance_self_digest::LayoutSnapshotLease::default();
        for &inst in pending_by_page.values().flatten() {
            let digests = self.flag_pending_self_overrides(inst, &mut layout_snapshots);
            if !digests.is_empty() {
                self_digests.insert(inst, digests);
            }
        }
        let mut fingerprints = crate::component_fingerprint::Fingerprints::default();
        let mut instance_roots = HashMap::new();
        let mut swap_mains_of: HashMap<NodeId, Vec<NodeId>> = HashMap::new();
        for &inst in pending_by_page.values().flatten() {
            // the stored texts are checked against the main too, also when the instance stores nothing else Studio reads
            if self.overrides.get(&inst).is_none_or(|o| o.fast_derived.is_empty() && o.texts.is_empty()) {
                continue;
            }
            if let Some(&main) = targets.get(&inst) {
                let swaps = self.record_swap_targets(inst);
                let mains = crate::component_fingerprint::instance_mains(&self.doc, inst, main, &swaps);
                let _ = fingerprints.of_mains(&self.doc, &mains);
                instance_roots.insert(inst, mains);
                swap_mains_of.insert(inst, swaps);
            }
        }
        let main_trust = fingerprints.into_trust();
        let mut derived_outlines: HashMap<usize, std::sync::Arc<[u8]>> = HashMap::new();
        for inst in pending_by_page.values().flatten() {
            let Some(ov) = self.overrides.get(inst) else { continue };
            for d in &ov.fast_derived {
                for &(idx, odd) in d.fill_geometry.iter().chain(d.stroke_geometry.iter()).flatten() {
                    if let (std::collections::hash_map::Entry::Vacant(slot), Some(path)) = (derived_outlines.entry(idx), self.blob_cache.get(&(idx, odd))) {
                        slot.insert(crate::fig_export::path_to_commands_blob(path).into());
                    }
                }
            }
        }
        let mut page_nodes: HashMap<NodeId, Vec<NodeId>> = HashMap::new();
        for &page in pending_by_page.keys() {
            let mut nodes = Vec::new();
            self.doc.walk(page, |n, _| {
                if self.override_keys.contains_key(&n.id)
                    || self.col_anchor_guids.contains_key(&n.id)
                    || self.row_anchor_guids.contains_key(&n.id)
                    || self.grid_col_track_ids.contains_key(&n.id)
                    || self.grid_row_track_ids.contains_key(&n.id)
                    || self.no_auto_layout.contains(&n.id)
                {
                    nodes.push(n.id);
                }
            });
            if !nodes.is_empty() {
                page_nodes.insert(page, nodes);
            }
        }
        let hydrator = std::sync::Arc::new(std::sync::Mutex::new(DeferredFigHydrator {
            pending_by_page,
            hydrated_pages,
            targets,
            done,
            ids: std::mem::take(&mut self.ids),
            overrides: std::mem::take(&mut self.overrides),
            override_keys: std::mem::take(&mut self.override_keys),
            col_anchor_guids: std::mem::take(&mut self.col_anchor_guids),
            row_anchor_guids: std::mem::take(&mut self.row_anchor_guids),
            grid_col_track_ids: std::mem::take(&mut self.grid_col_track_ids),
            grid_row_track_ids: std::mem::take(&mut self.grid_row_track_ids),
            no_auto_layout: std::mem::take(&mut self.no_auto_layout),
            copy_run_sids: std::mem::take(&mut self.copy_run_sids),
            copy_layer_decoration: std::mem::take(&mut self.copy_layer_decoration),
            scales: std::mem::take(&mut self.scales),
            path_cache: std::mem::take(&mut self.path_cache),
            blob_cache: std::mem::take(&mut self.blob_cache),
            expanded_comps: std::mem::take(&mut self.expanded_comps),
            text_style_ids: self.text_style_ids.clone(),
            next_clone: self.next_clone,
            clone_budget_total: self.clone_budget_total,
            cloned_nodes: self.cloned_nodes,
            budget_exhausted: self.budget_exhausted,
            unexpanded_instances: BTreeSet::new(),
            last_error: None,
            instance_roots,
            main_trust,
            derived_outlines,
            swap_mains_of,
            self_digests,
            layout_inputs_at_open: designos_doc::layout_inputs_outside_layers_hash(&self.doc),
            staged_copies: HashMap::new(),
            page_nodes,
            self_weak: std::sync::Weak::new(),
            live_stash_count: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            live_stash_records: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            dropped_duplicate_records: 0,
            _layout_snapshots: layout_snapshots,
        }));
        if let Ok(mut guard) = hydrator.lock() {
            guard.self_weak = std::sync::Arc::downgrade(&hydrator);
        }
        self.doc.page_hydrator = Some(hydrator);
    }

    /// Flags on the still childless instance `inst` the fields its file record overrides on the instance itself (the
    /// entry that names its main), as opening its page would, so that syncing a main component leaves them alone. Returns
    /// the digests of the instance's overridden fields as they are now (see [`crate::instance_self_digest`]).
    fn flag_pending_self_overrides(
        &mut self,
        inst: NodeId,
        layout_snapshots: &mut crate::instance_self_digest::LayoutSnapshotLease,
    ) -> BTreeMap<OverrideField, u64> {
        let mut flagged: Vec<OverrideField> = Vec::new();
        let mut own_sets: Vec<Value> = Vec::new();
        if let Some(ov) = self.overrides.get(&inst) {
            // A field a save can restate is flagged by the keys the file's own entry carries, not by what the loader made
            // of them: it folds, renames and drops some (a style link without paints, for one).
            flagged.extend(ov.own_keys.iter().filter_map(|k| crate::own_entry_keys::field_stated_by(k)));
            // The remaining fields (text and layout metadata without a restate path) are only kept from syncing.
            let mut no_maps = HashMap::new();
            for e in ov.set.iter().filter(|e| e.path.len() <= 1) {
                if self.resolve_path_cached(inst, &e.path, &mut no_maps) != Some(inst) {
                    continue;
                }
                if let Some(obj) = e.set.as_object() {
                    flagged.extend(obj.keys().filter_map(|k| override_field(k, false)).filter(|f| !crate::instance_self_digest::SELF_FIELDS.contains(f)));
                }
                own_sets.push(e.set.clone());
            }
        }
        // The raw keys are spent once the fields are flagged; the hydrator keeps the rest of the record.
        if let Some(ov) = self.overrides.get_mut(&inst) {
            ov.own_keys = Vec::new();
        }
        let mut layout_snapshot = None;
        if flagged.contains(&OverrideField::Layout) {
            let outer_fp = self.doc.get(inst).and_then(|n| Some((n.kind.frame_props()?.clone(), n.component.layout_cleared)));
            let was_no_al = self.no_auto_layout.contains(&inst);
            let prev_col_ids = self.grid_col_track_ids.get(&inst).cloned();
            let prev_row_ids = self.grid_row_track_ids.get(&inst).cloned();
            if let Some(comp) = self.doc.get(inst).and_then(|n| match &n.kind {
                NodeKind::Instance { component: Some(c), .. } => Some(*c),
                _ => n.component.source,
            }) {
                self.inherit_grid_auto_layout(inst, comp);
            }
            for set in &own_sets {
                self.apply_frame_layout_override(inst, set);
            }
            if was_no_al {
                self.no_auto_layout.insert(inst);
            } else {
                self.no_auto_layout.remove(&inst);
            }
            match prev_col_ids {
                Some(ids) => {
                    self.grid_col_track_ids.insert(inst, ids);
                }
                None => {
                    self.grid_col_track_ids.remove(&inst);
                }
            }
            match prev_row_ids {
                Some(ids) => {
                    self.grid_row_track_ids.insert(inst, ids);
                }
                None => {
                    self.grid_row_track_ids.remove(&inst);
                }
            }
            if let (Some((outer_fp, outer_cleared)), Some(node)) = (outer_fp, self.doc.get(inst)) {
                if let Some(seeded_fp) = node.kind.frame_props().cloned() {
                    layout_snapshot = Some(crate::instance_self_digest::UnopenedLayoutSnapshot {
                        outer_fp,
                        outer_cleared,
                        seeded_fp,
                        seeded_cleared: node.component.layout_cleared,
                    });
                }
            }
        }
        let holds_derived = self.overrides.get(&inst).is_some_and(|o| !o.fast_derived.is_empty());
        let Some(node) = self.doc.get_mut(inst) else { return BTreeMap::new() };
        for field in flagged {
            node.component.add_fig_own_entry_flag(field);
        }
        let mut digests = crate::instance_self_digest::digests(node);
        if let Some(snapshot) = layout_snapshot {
            digests.insert(OverrideField::Layout, layout_snapshots.record(snapshot));
        }
        // The derived data of the instance was computed for the size it has now, flagged or not.
        if holds_derived {
            digests.entry(OverrideField::Size).or_insert_with(|| crate::instance_self_digest::size_digest(node));
            // A derived self entry can also restate the instance transform. Capture it even when
            // the own entry did not flag Transform, so a direct move cannot be undone on reopen.
            digests.entry(OverrideField::Transform).or_insert_with(|| crate::instance_self_digest::transform_digest(node));
        }
        digests
    }

    /// Instances of components defined in other files (`remote: true` in the
    /// REST `components` map, or simply absent from this file) get a stand-in
    /// main component on the hidden library page, grouped under a placeholder
    /// library named after the file key, so they keep working and are listed
    /// as coming from another file.
    fn link_remote_components(&mut self, v: &Value) {
        let unresolved = std::mem::take(&mut self.unresolved);
        if unresolved.is_empty() {
            return;
        }
        let file_key = fstr(v, "fileKey").or_else(|| fstr(v, "file_key")).unwrap_or("external");
        let library_id = format!("{}{file_key}", designos_doc::REMOTE_LIBRARY_PREFIX);
        let meta = v.get("components").and_then(Value::as_object);
        // Group by component key (falling back to the REST id), in first-use order.
        let mut order: Vec<String> = Vec::new();
        let mut groups: BTreeMap<String, (String, Vec<NodeId>)> = BTreeMap::new();
        for (inst, cid) in unresolved {
            let info = meta.and_then(|m| m.get(&cid));
            let key = info.and_then(|c| fstr(c, "key")).map(String::from).unwrap_or_else(|| cid.clone());
            let name = info.and_then(|c| fstr(c, "name")).map(String::from).or_else(|| self.doc.get(inst).map(|n| n.name.clone())).unwrap_or_default();
            if !groups.contains_key(&key) {
                order.push(key.clone());
            }
            groups.entry(key).or_insert_with(|| (name, Vec::new())).1.push(inst);
        }
        for key in order {
            let (name, insts) = &groups[&key];
            for i in insts {
                if let Some(NodeKind::Instance { component_key, .. }) = self.doc.get_mut(*i).map(|n| &mut n.kind) {
                    component_key.get_or_insert_with(|| key.clone());
                }
            }
            designos_doc::link_remote_component(&mut self.doc, &library_id, &key, name, insts);
        }
    }

    /// Maps collected prototype data (REST ids) onto the imported nodes.
    fn resolve_proto(&mut self) {
        let res = crate::proto::Resolver { ids: &self.ids, overlay: &self.overlay_props };
        let mut reactions = Vec::new();
        for (id, raw) in std::mem::take(&mut self.proto) {
            reactions.push((id, res.reactions(&raw)));
        }
        let mut flows = Vec::new();
        for (page, canvas) in std::mem::take(&mut self.flow_pages) {
            flows.extend(res.flows(page, &canvas));
        }
        for (id, r) in reactions {
            if let Some(n) = self.doc.get_mut(id) {
                n.prototype.reactions = r;
            }
        }
        self.doc.flows.extend(flows);
    }

    /// Sets `ComponentLink::source` on the children REST already inlined under
    /// instances (matching `I<instance>;<id>` ids to the main component's
    /// nodes) and on every instance root.
    fn link_sources(&mut self, targets: &BTreeMap<NodeId, NodeId>) {
        for inst in targets.keys() {
            let mut stack: Vec<NodeId> = self.doc.get(*inst).map(|n| n.children.clone()).unwrap_or_default();
            while let Some(d) = stack.pop() {
                let Some(n) = self.doc.get(d) else { continue };
                let kids = n.children.clone();
                let src = n
                    .source_id
                    .as_deref()
                    .and_then(counterpart_key)
                    .or_else(|| self.override_keys.get(&d).map(|s| s.to_string()))
                    .and_then(|k| self.ids.get(&k).copied())
                    .filter(|s| *s != d);
                if let (Some(s), Some(m)) = (src, self.doc.get_mut(d)) {
                    m.component.source = Some(s);
                }
                stack.extend(kids);
            }
        }
        for (inst, comp) in targets {
            if let Some(n) = self.doc.get_mut(*inst) {
                if n.component.source.is_none() {
                    n.component.source = Some(*comp);
                }
            }
            let mut pair_stack = vec![(*inst, *comp)];
            while let Some((ic_parent, cc_parent)) = pair_stack.pop() {
                let ic_kids = self.doc.get(ic_parent).map(|n| n.children.clone()).unwrap_or_default();
                let cc_kids = self.doc.get(cc_parent).map(|n| n.children.clone()).unwrap_or_default();
                for (idx, ic) in ic_kids.into_iter().enumerate() {
                    let Some(in_node) = self.doc.get(ic).cloned() else { continue };
                    let matched_cc = cc_kids
                        .get(idx)
                        .copied()
                        .filter(|&cc| self.doc.get(cc).is_some_and(|cn| cn.name == in_node.name))
                        .or_else(|| cc_kids.iter().copied().find(|&cc| self.doc.get(cc).is_some_and(|cn| cn.name == in_node.name)));
                    let Some(cc) = matched_cc else { continue };
                    if in_node.component.source.is_none() || in_node.component.source == instance_component(&in_node) {
                        if let Some(m) = self.doc.get_mut(ic) {
                            m.component.source = Some(cc);
                        }
                    }
                    if !matches!(in_node.kind, NodeKind::Instance { .. }) && in_node.kind.is_container() {
                        pair_stack.push((ic, cc));
                    }
                }
            }
            if self.node_lock_fields.contains(inst) {
                let differs = self.doc.get(*inst).map(|n| n.lock_aspect) != self.doc.get(*comp).map(|n| n.lock_aspect);
                if differs {
                    if let Some(n) = self.doc.get_mut(*inst) {
                        n.component.overrides.insert(OverrideField::LockAspect);
                    }
                }
            }
        }
        // An override key names a layer inside one level's main, but the first loop above resolved it against the whole
        // file, which links a nested copy's layers past the levels in between. Relink them level by level, to the layer
        // one level up; links that are already right (every copy built from a Figma-authored file) are not touched.
        relink_copy_layers(&mut self.doc);
    }

    fn resolve_pref_target(&self, pref_key: &str) -> Option<NodeId> {
        self.ids
            .get(pref_key)
            .copied()
            .or_else(|| self.library_keys.iter().find_map(|(&nid, (k, _))| (k == pref_key).then_some(nid)))
            .or_else(|| self.component_keys.iter().find_map(|(sid, k)| (k == pref_key).then(|| self.ids.get(sid).copied()).flatten()))
            .or_else(|| crate::fig::strip_fallback_comp_key(pref_key).and_then(|g| self.ids.get(&g).copied()))
    }

    fn resolve_swaps(&mut self) {
        for (node, name, rest_id, is_def) in std::mem::take(&mut self.pending_swaps) {
            if let Some(pref_key) = rest_id.strip_prefix("PREF:") {
                let Some(target) = self.resolve_pref_target(pref_key) else { continue };
                let Some(n) = self.doc.get_mut(node) else { continue };
                if let Some(d) = n.component.props.iter_mut().find(|d| d.name == name) {
                    if let PropKind::InstanceSwap { preferred } = &mut d.kind {
                        if !preferred.contains(&target) {
                            preferred.push(target);
                        }
                    }
                }
                continue;
            }
            if let Some(pref_key) = rest_id.strip_prefix("SLOTPREF:") {
                let Some(target) = self.resolve_pref_target(pref_key) else { continue };
                let Some(n) = self.doc.get_mut(node) else { continue };
                // A slot may list preferred components without ever writing a `slotPropConfig`.
                let cfg = n.component.slot_configs.entry(name).or_default();
                if !cfg.preferred.contains(&target) {
                    cfg.preferred.push(target);
                }
                continue;
            }
            if let Some(slot_csv) = rest_id.strip_prefix("SLOT:") {
                let ids: Vec<NodeId> = if slot_csv.is_empty() {
                    Vec::new()
                } else {
                    slot_csv
                        .split(',')
                        .filter_map(|part| {
                            let part = part.trim();
                            if part.parse::<u64>().is_ok() {
                                return None;
                            }
                            self.ids.get(part).copied()
                        })
                        .collect()
                };
                if let Some(n) = self.doc.get_mut(node) {
                    n.component.values.insert(name, PropValue::Slot(ids));
                }
                continue;
            }
            let target = self.ids.get(&rest_id).copied().unwrap_or(NodeId(0));
            let Some(n) = self.doc.get_mut(node) else { continue };
            if is_def {
                if let Some(d) = n.component.props.iter_mut().find(|d| d.name == name) {
                    d.default = PropValue::Instance(target);
                }
            } else if target.0 == 0 {
                n.component.values.remove(&name);
            } else {
                n.component.values.insert(name, PropValue::Instance(target));
            }
        }
    }

    /// REST `overrides[].overriddenFields` -> `ComponentLink::overrides`.
    fn apply_rest_overrides(&mut self) {
        for (_inst, nid, fields) in std::mem::take(&mut self.rest_overrides) {
            let Some(&id) = self.ids.get(&nid) else { continue };
            let Some(n) = self.doc.get_mut(id) else { continue };
            let is_text = matches!(n.kind, NodeKind::Text(_));
            for f in &fields {
                if let Some(of) = override_field(f, is_text) {
                    n.component.overrides.insert(of);
                }
                // Sync keeps a grid alignment axis only when that axis is flagged, so name the axis here too.
                match f.as_str() {
                    "gridChildHorizontalAlign" => n.component.grid_align_overrides[0] = true,
                    "gridChildVerticalAlign" => n.component.grid_align_overrides[1] = true,
                    _ => {}
                }
            }
        }
    }

    /// Marks every instance slot whose direct children are not pure mirrors of its main component
    /// slot (including component instance children and emptied slots) with
    /// `OverrideField::SlotContent` so a subsequent `sync_component_instances` preserves them.
    fn mark_custom_instance_slots(&mut self) {
        let to_mark: Vec<NodeId> = self
            .doc
            .nodes
            .values()
            .filter(|slot| {
                if !designos_doc::is_instance_slot(&self.doc, slot.id) {
                    return false;
                }
                if let Some(main_slot) = slot.component.source.and_then(|s| self.doc.get(s)) {
                    slot.children.len() != main_slot.children.len()
                        || slot.children.iter().zip(&main_slot.children).any(|(&ic, &rc)| self.doc.get(ic).and_then(|ch| ch.component.source) != Some(rc))
                } else {
                    slot.children.iter().any(|&c| self.doc.get(c).is_some_and(|ch| ch.component.source.is_none()))
                }
            })
            .map(|slot| slot.id)
            .collect();
        for id in to_mark {
            if let Some(slot) = self.doc.get_mut(id) {
                slot.component.overrides.insert(OverrideField::SlotContent);
            }
        }
    }

    fn fresh_id(&mut self) -> Result<NodeId, FigError> {
        let id = NodeId(self.next_clone);
        self.next_clone = self.next_clone.checked_add(1).ok_or_else(|| FigError::Format("node id space exhausted".into()))?;
        Ok(id)
    }

    /// Expands `inst`, first expanding instances nested inside its component so
    /// their (overridden) children are copied too.
    ///
    /// Iterative post-order walk on an explicit stack, so a chain of any depth is expanded completely
    /// (inner components first, each before it is cloned) without growing the call stack. An instance is
    /// entered once (`done`) and a component's nested instances are listed once (`expanded_comps`), which
    /// keeps component cycles finite.
    ///
    /// An instance swap needs the new component's nested instances expanded before its contents are copied.
    /// Those components are known before the swap runs (see [`Self::swap_target_components`]), so their nested
    /// instances are scheduled on the same stack ahead of the step that applies the swap, instead of being
    /// expanded from inside it, which would grow the call stack with the length of a swap chain.
    fn expand_rec(&mut self, inst: NodeId, targets: &BTreeMap<NodeId, NodeId>, done: &mut BTreeSet<NodeId>) -> Result<(), FigError> {
        enum Step {
            Enter(NodeId),
            Finish(NodeId, NodeId),
            Apply(NodeId),
        }
        let mut stack = vec![Step::Enter(inst)];
        while let Some(step) = stack.pop() {
            match step {
                Step::Enter(inst) => {
                    if !done.insert(inst) {
                        continue;
                    }
                    let Some(&comp) = targets.get(&inst) else { continue };
                    stack.push(Step::Finish(inst, comp));
                    // Reversed so the lowest id is expanded first, which keeps clone ids deterministic.
                    stack.extend(self.take_nested_instances(comp, targets).into_iter().rev().map(Step::Enter));
                }
                Step::Finish(inst, comp) => {
                    self.expand_instance(inst, comp)?;
                    if self.unexpanded_instances.contains(&inst) {
                        continue;
                    }
                    if let Some(s) = self.scales.get(&inst).copied() {
                        self.scale_contents(inst, s);
                    }
                    stack.push(Step::Apply(inst));
                    let swap_nested_instances: Vec<NodeId> =
                        self.swap_target_components(inst).into_iter().flat_map(|comp| self.take_nested_instances(comp, targets)).collect();
                    stack.extend(swap_nested_instances.into_iter().rev().map(Step::Enter));
                }
                Step::Apply(inst) => {
                    // Property values first: an instance swap changes which nodes the overrides address.
                    self.apply_props(inst, targets, done)?;
                    self.apply_overrides(inst, targets, done)?;
                }
            }
        }
        Ok(())
    }

    /// Scales the copied children of an instance made with the scale tool
    /// (`uniformScaleFactor`): positions, sizes, radii, strokes, text sizes,
    /// layout spacing, child margins and geometry. Overrides and derived data are applied after.
    fn scale_contents(&mut self, inst: NodeId, s: f32) {
        fn scale_path(p: &mut Path, s: f32) {
            let f = |v: &mut Vec2| *v = Vec2::new(v.x * s, v.y * s);
            for c in &mut p.cmds {
                match c {
                    PathCmd::MoveTo(a) | PathCmd::LineTo(a) => f(a),
                    PathCmd::QuadTo(a, b) => {
                        f(a);
                        f(b);
                    }
                    PathCmd::CubicTo(a, b, c) => {
                        f(a);
                        f(b);
                        f(c);
                    }
                    PathCmd::Close => {}
                }
            }
        }
        let mut stack: Vec<NodeId> = self.doc.get(inst).map(|n| n.children.clone()).unwrap_or_default();
        while let Some(d) = stack.pop() {
            let Some(n) = self.doc.get_mut(d) else { continue };
            stack.extend(n.children.iter().copied());
            n.transform.tx *= s;
            n.transform.ty *= s;
            n.size = Vec2::new(n.size.x * s, n.size.y * s);
            for r in &mut n.corner_radii {
                *r *= s;
            }
            n.stroke.weight *= s;
            n.layout_child.margin.iter_mut().for_each(|m| *m *= s);
            for g in n.fill_geometry.iter_mut().chain(n.stroke_geometry.iter_mut()).flatten() {
                scale_path(g, s);
            }
            n.stamp_stroke_geometry();
            match &mut n.kind {
                // Figma keeps the text style link of a text in a scaled instance and draws the style at the
                // instance's scale: the factor goes with the layer, so a style or variable value applied
                // to it later is multiplied too.
                NodeKind::Text(t) => t.apply_uniform_scale(s),
                NodeKind::Vector { paths, network } => {
                    paths.iter_mut().for_each(|p| scale_path(p, s));
                    if let Some(net) = network {
                        *net = net.transformed(&Affine::scale(s, s));
                    }
                }
                k => {
                    if let Some(al) = k.frame_props_mut().and_then(|f| f.auto_layout.as_mut()) {
                        al.item_spacing *= s;
                        if let Some(c) = &mut al.counter_spacing {
                            *c *= s;
                        }
                        al.padding.iter_mut().for_each(|p| *p *= s);
                    }
                }
            }
        }
    }

    /// Components the file's record for `inst` swaps nested instances to.
    fn record_swap_targets(&self, inst: NodeId) -> Vec<NodeId> {
        let mut out: Vec<NodeId> = Vec::new();
        if let Some(ov) = self.overrides.get(&inst) {
            for e in &ov.set {
                out.extend(fstr(&e.set, "componentId").and_then(|c| self.ids.get(c)).copied());
                if let Some(props) = e.set.get("componentProperties").and_then(Value::as_object) {
                    let swapped = props.values().filter(|p| fstr(p, "type") == Some("INSTANCE_SWAP")).filter_map(|p| p.get("value").and_then(Value::as_str));
                    out.extend(swapped.filter_map(|c| self.ids.get(c)).copied());
                }
            }
        }
        out.retain(|t| matches!(self.doc.get(*t).map(|n| &n.kind), Some(NodeKind::Component(_))));
        out.sort();
        out.dedup();
        out
    }

    /// Components the instance's property values and overrides may swap a nested instance to (a superset is
    /// harmless: listing a component's nested instances earlier does not change what they expand to).
    fn swap_target_components(&self, inst: NodeId) -> Vec<NodeId> {
        let mut out: Vec<NodeId> = Vec::new();
        if let Some(ov) = self.overrides.get(&inst) {
            for e in &ov.set {
                out.extend(fstr(&e.set, "componentId").and_then(|c| self.ids.get(c)).copied());
                if let Some(props) = e.set.get("componentProperties").and_then(Value::as_object) {
                    let swapped = props.values().filter(|p| fstr(p, "type") == Some("INSTANCE_SWAP")).filter_map(|p| p.get("value").and_then(Value::as_str));
                    out.extend(swapped.filter_map(|c| self.ids.get(c)).copied());
                }
            }
        }
        if self.has_instance_swap_values {
            let mut stack = vec![inst];
            while let Some(d) = stack.pop() {
                let Some(n) = self.doc.get(d) else { continue };
                stack.extend(n.children.iter().copied());
                out.extend(n.component.values.values().filter_map(|v| match v {
                    PropValue::Instance(t) if t.0 != 0 => Some(*t),
                    _ => None,
                }));
            }
        }
        out.retain(|t| matches!(self.doc.get(*t).map(|n| &n.kind), Some(NodeKind::Component(_))));
        out
    }

    /// Expands the instances inside `comp` (innermost first).
    fn expand_nested(&mut self, comp: NodeId, targets: &BTreeMap<NodeId, NodeId>, done: &mut BTreeSet<NodeId>) -> Result<(), FigError> {
        for n in self.take_nested_instances(comp, targets) {
            self.expand_rec(n, targets, done)?;
        }
        Ok(())
    }

    /// Instances inside `comp` that still have to be expanded, lowest id first; empty once `comp` was listed.
    fn take_nested_instances(&mut self, comp: NodeId, targets: &BTreeMap<NodeId, NodeId>) -> Vec<NodeId> {
        if !self.expanded_comps.insert(comp) {
            return Vec::new();
        }
        if let Some(writes) = self.loader_writes.as_mut() {
            writes.about_to_write(&self.doc, comp);
        }
        let mut stack = vec![comp];
        let mut nested = Vec::new();
        while let Some(n) = stack.pop() {
            if let Some(node) = self.doc.get(n) {
                if n != comp && targets.contains_key(&n) {
                    nested.push(n);
                }
                stack.extend(node.children.iter().copied());
            }
        }
        nested.sort();
        nested
    }

    /// Applies the instance's component property values to the nodes of its
    /// copy that are bound to them: visibility, text, and instance swaps.
    fn apply_props(&mut self, inst: NodeId, targets: &BTreeMap<NodeId, NodeId>, done: &mut BTreeSet<NodeId>) -> Result<(), FigError> {
        let values = match self.doc.get(inst) {
            Some(n) if !n.component.values.is_empty() => n.component.values.clone(),
            _ => return Ok(()),
        };
        let mut stack: Vec<NodeId> = self.doc.get(inst).map(|n| n.children.clone()).unwrap_or_default();
        while let Some(d) = stack.pop() {
            let Some(n) = self.doc.get(d) else { continue };
            stack.extend(n.children.iter().copied());
            let bindings: Vec<(OverrideField, String)> = n.component.bindings.iter().map(|(f, p)| (*f, p.clone())).collect();
            for (field, prop) in bindings {
                match (field, values.get(&prop)) {
                    (OverrideField::Visible, Some(PropValue::Bool(b))) => {
                        if let Some(n) = self.doc.get_mut(d) {
                            n.visible = *b;
                        }
                    }
                    (OverrideField::Characters, Some(PropValue::Text(s))) => {
                        if let Some(NodeKind::Text(t)) = self.doc.get_mut(d).map(|n| &mut n.kind) {
                            t.content = s.clone();
                            t.runs.clear();
                            t.lists.clear();
                            // the runs the copy had are gone, and so are their ids
                            self.copy_run_sids.insert(d, Vec::new());
                        }
                    }
                    (OverrideField::MainComponent, Some(PropValue::Instance(target))) => self.swap_nested(d, *target, targets, done)?,
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// REST name override metadata is applied after expansion, so consult the
    /// source id while an instance swap is being applied.
    fn has_pending_rest_name_override(&self, id: NodeId) -> bool {
        let source_id = self.doc.get(id).and_then(|n| n.source_id.as_deref()).map(str::to_owned);
        self.rest_overrides
            .iter()
            .any(|(_, nid, fields)| fields.iter().any(|field| field == "name") && (source_id.as_deref() == Some(nid) || self.ids.get(nid).copied() == Some(id)))
    }

    /// Points the nested instance `d` at `target`, updates its component shell
    /// properties to `target`'s defaults, rebuilds its children, and re-applies
    /// `d`'s own component property values.
    fn swap_nested(&mut self, d: NodeId, target: NodeId, targets: &BTreeMap<NodeId, NodeId>, done: &mut BTreeSet<NodeId>) -> Result<(), FigError> {
        let current = match self.doc.get(d).map(|n| &n.kind) {
            Some(NodeKind::Instance { component, .. }) => *component,
            _ => return Ok(()),
        };
        if current == Some(target) {
            return Ok(());
        }
        let current_size = current.and_then(|c| self.doc.get(c)).map(|n| n.size);
        let Some(target_node) = self.doc.get(target).cloned() else {
            return Ok(());
        };
        let NodeKind::Component(target_fp) = &target_node.kind else {
            return Ok(());
        };
        self.expand_nested(target, targets, done)?;
        for k in self.doc.get(d).map(|n| n.children.clone()).unwrap_or_default() {
            let _ = self.doc.remove(k);
        }
        let current_name_is_component_name =
            self.doc.get(d).and_then(|n| current.and_then(|c| self.doc.get(c)).map(|source| n.name == source.name)).unwrap_or(false);
        let pending_rest_name_override = self.has_pending_rest_name_override(d);
        // Inside scaled instances the box of `d` is drawn at the scale of the instances around it, and its contents
        // also at its own scale. Sizes are compared and laid out at the main's scale, then scaled back.
        let around = self.uniform_scale_above(d);
        let contents = around * self.instance_uniform_scale(d);
        if let Some(dn) = self.doc.get_mut(d) {
            let own = contents / around;
            let keep_resized = current_size.is_some_and(|cs| (dn.size.x / around - cs.x * own).abs() > 1e-4 || (dn.size.y / around - cs.y * own).abs() > 1e-4);
            dn.kind = NodeKind::Instance { frame: target_fp.clone(), component: Some(target), component_key: None };
            if current_name_is_component_name && !dn.component.overrides.contains(&OverrideField::Name) && !pending_rest_name_override {
                dn.name = target_node.name.clone();
            }
            if !keep_resized {
                dn.size = Vec2::new(target_node.size.x * contents, target_node.size.y * contents);
            }
            dn.fills = target_node.fills;
            dn.stroke = target_node.stroke;
            dn.effects = target_node.effects;
            dn.opacity = target_node.opacity;
            dn.blend = target_node.blend;
            dn.is_mask = target_node.is_mask;
            dn.mask_type = target_node.mask_type;
            dn.corner_radii = target_node.corner_radii;
            dn.corner_smoothing = target_node.corner_smoothing;
            dn.fill_geometry = target_node.fill_geometry;
            dn.stroke_geometry = target_node.stroke_geometry;
            dn.stroke_geometry_for = target_node.stroke_geometry_for;
            dn.style_refs = target_node.style_refs;
            dn.variables.bindings = target_node.variables.bindings;
            dn.component.variant_props = target_node.component.variant_props;
        }
        if contents == 1.0 {
            self.expand_instance(d, target)?;
        } else {
            // The copy is laid out against the main at the main's scale (so its constraints resize nothing that the
            // scale itself explains), then drawn at the scale the old contents had.
            let drawn = self.doc.get(d).map(|n| n.size);
            if let (Some(dn), Some(sz)) = (self.doc.get_mut(d), drawn) {
                dn.size = Vec2::new(sz.x / contents, sz.y / contents);
            }
            self.expand_instance(d, target)?;
            if let (Some(dn), Some(sz)) = (self.doc.get_mut(d), drawn) {
                dn.size = sz;
            }
            if !self.unexpanded_instances.contains(&d) {
                self.scale_contents(d, contents);
            }
        }
        if !self.unexpanded_instances.contains(&d) {
            self.apply_props(d, targets, done)?;
        }
        Ok(())
    }

    /// The scale instance `d` itself is drawn at: the product of the `uniformScaleFactor`s of the instances it sits
    /// in (not its own). A copy of a scaled instance takes the factor of the instance it mirrors.
    fn uniform_scale_above(&self, d: NodeId) -> f32 {
        let mut s = 1.0f32;
        let mut cur = self.doc.get(d).and_then(|n| n.parent);
        for _ in 0..MAX_DEPTH {
            let Some(id) = cur else { break };
            let Some(n) = self.doc.get(id) else { break };
            if matches!(n.kind, NodeKind::Instance { .. }) {
                s *= self.instance_uniform_scale(id);
            }
            cur = n.parent;
        }
        if s.is_finite() && s > 0.0 {
            s
        } else {
            1.0
        }
    }

    /// The `uniformScaleFactor` of instance `inst`, or of the instance it is a copy of; 1 when it has none.
    fn instance_uniform_scale(&self, inst: NodeId) -> f32 {
        let mut cur = Some(inst);
        for _ in 0..MAX_DEPTH {
            let Some(id) = cur else { break };
            if let Some(&s) = self.scales.get(&id) {
                return s;
            }
            cur = self.doc.get(id).and_then(|n| n.component.source);
        }
        1.0
    }

    /// `.fig` library components of internal-only canvases become external
    /// assets of placeholder libraries (one per `sourceLibraryKey`), and the
    /// instances using them learn their component key.
    fn register_library_assets(&mut self) {
        let Some(lp) = self.doc.library_page else { return };
        if self.library_keys.is_empty() {
            return;
        }
        let keys = std::mem::take(&mut self.library_keys);
        let mut lib_comp_keys: HashMap<NodeId, String> = HashMap::new();
        for (node, (key, lib)) in &keys {
            let Some(n) = self.doc.get(*node) else { continue };
            if !self.doc.is_ancestor(lp, *node) {
                continue;
            }
            lib_comp_keys.insert(*node, key.clone());
            let in_set = n.parent.and_then(|p| self.doc.get(p)).is_some_and(|p| matches!(p.kind, NodeKind::ComponentSet(_)));
            if in_set {
                continue;
            }
            let kind = if matches!(n.kind, NodeKind::ComponentSet(_)) { LibraryAssetKind::ComponentSet } else { LibraryAssetKind::Component };
            let library_id = format!("{}{}", REMOTE_LIBRARY_PREFIX, lib.as_deref().unwrap_or("file"));
            self.doc.library.external.insert(local_key(&library_id, key), ExternalAsset { library_id, version: 0, kind, node: Some(*node), local_key: None });
        }
        for n in self.doc.nodes.values_mut() {
            if let NodeKind::Instance { component: Some(comp), component_key, .. } = &mut n.kind {
                if component_key.is_none() {
                    if let Some(key) = lib_comp_keys.get(comp) {
                        *component_key = Some(key.clone());
                    }
                }
            }
        }
        self.library_keys = keys;
    }

    /// An override that sets some layout field (padding, spacing, sizing, clipping ...) without restating
    /// `layoutMode` changes only that field: the node keeps the auto layout of the component it mirrors.
    /// An instance root does not carry that layout yet unless it is a grid, so copy it before the fields apply.
    fn inherit_auto_layout_for_partial_override(&mut self, id: NodeId, set: &Value) {
        let Some(obj) = set.as_object() else { return };
        if !obj.keys().any(|k| override_field(k, false) == Some(OverrideField::Layout)) {
            return;
        }
        let Some(n) = self.doc.get(id) else { return };
        if n.kind.frame_props().is_none_or(|fp| fp.auto_layout.is_some()) {
            return;
        }
        let master = match &n.kind {
            NodeKind::Instance { component: Some(c), .. } => Some(*c),
            _ => n.component.source,
        };
        let inherited = master.and_then(|m| self.doc.get(m)).and_then(|m| m.kind.frame_props()).and_then(|fp| fp.auto_layout.clone());
        if let Some(fp) = self.doc.get_mut(id).and_then(|n| n.kind.frame_props_mut()) {
            fp.auto_layout = inherited;
        }
    }

    fn apply_frame_layout_override(&mut self, id: NodeId, set: &Value) {
        if fstr(set, "layoutMode") != Some("NONE") && !self.no_auto_layout.contains(&id) {
            self.inherit_auto_layout_for_partial_override(id, set);
        }
        let Some(n) = self.doc.get_mut(id) else { return };
        let Some(fp) = n.kind.frame_props_mut() else { return };
        let prev_tracks = (set.get("_gridColumnTrackIds").is_some() || set.get("_gridRowTrackIds").is_some())
            .then(|| fp.auto_layout.as_ref().map(|al| (al.grid_col_tracks.clone(), al.grid_row_tracks.clone())))
            .flatten();
        if let Some(c) = fbool(set, "clipsContent") {
            fp.clips_content = c;
        }
        if set.get("layoutGrids").is_some() {
            fp.grids = farr(set, "layoutGrids").iter().filter_map(parse_grid).collect();
        }
        if fstr(set, "layoutMode") == Some("NONE") {
            fp.auto_layout = None;
            n.component.layout_cleared = true;
            self.no_auto_layout.insert(id);
            self.grid_col_track_ids.remove(&id);
            self.grid_row_track_ids.remove(&id);
        } else if fp.auto_layout.is_none() && set.get("layoutMode").is_some() {
            fp.auto_layout = frame_props(set).auto_layout;
            n.component.layout_cleared = fp.auto_layout.is_none();
            if fp.auto_layout.is_none() {
                self.no_auto_layout.insert(id);
                self.grid_col_track_ids.remove(&id);
                self.grid_row_track_ids.remove(&id);
            } else {
                self.no_auto_layout.remove(&id);
            }
        } else if let Some(al) = fp.auto_layout.as_mut() {
            if set.get("layoutMode").is_some() {
                n.component.layout_cleared = false;
                self.no_auto_layout.remove(&id);
            }
            match fstr(set, "layoutMode") {
                Some("HORIZONTAL") => al.direction = LayoutDirection::Horizontal,
                Some("VERTICAL") => al.direction = LayoutDirection::Vertical,
                Some("GRID") => al.direction = LayoutDirection::Grid,
                _ => {}
            }
            let align = |s: &str| match s {
                "CENTER" => LayoutAlign::Center,
                "MAX" => LayoutAlign::End,
                "SPACE_BETWEEN" => LayoutAlign::SpaceBetween,
                "SPACE_AROUND" => LayoutAlign::SpaceAround,
                "SPACE_EVENLY" => LayoutAlign::SpaceEvenly,
                "BASELINE" => LayoutAlign::Baseline,
                _ => LayoutAlign::Start,
            };
            let sizing = |s: &str| if s == "AUTO" { Sizing::Hug } else { Sizing::Fixed };
            if let Some(x) = fnum(set, "itemSpacing") {
                al.item_spacing = x;
            }
            if let Some(x) = fnum(set, "counterAxisSpacing") {
                al.counter_spacing = Some(x);
            }
            for (idx, k) in [(0, "paddingTop"), (1, "paddingRight"), (2, "paddingBottom"), (3, "paddingLeft")] {
                if let Some(x) = fnum(set, k) {
                    al.padding[idx] = x;
                }
            }
            if let Some(s) = fstr(set, "primaryAxisAlignItems") {
                al.primary_align = align(s);
            }
            if let Some(s) = fstr(set, "counterAxisAlignItems") {
                al.counter_align = align(s);
            }
            if let Some(s) = fstr(set, "counterAxisAlignContent") {
                al.counter_align_content = if s == "SPACE_BETWEEN" { CounterAlignContent::SpaceBetween } else { CounterAlignContent::Auto };
            }
            if let Some(n) = fnum(set, "stackLayoutVersion") {
                al.layout_version = n.clamp(0.0, u8::MAX as f32) as u8;
            }
            if let Some(s) = fstr(set, "primaryAxisSizingMode") {
                al.primary_sizing = sizing(s);
            }
            if let Some(s) = fstr(set, "counterAxisSizingMode") {
                al.counter_sizing = sizing(s);
            }
            if let Some(w) = fstr(set, "layoutWrap") {
                al.wrap = w == "WRAP";
            }
            if let Some(b) = fbool(set, "strokesIncludedInLayout") {
                al.stroke_included = b;
            }
            if let Some(b) = fbool(set, "itemReverseZIndex") {
                al.reverse_z = b;
            }
            if let Some(s) = fstr(set, "gridColumnsSizing") {
                let (cols, tracks) = parse_grid_sizing(s);
                if cols > 0 {
                    al.grid_columns = cols;
                    al.grid_col_tracks = tracks;
                }
            }
            if let Some(s) = fstr(set, "gridRowsSizing") {
                let (rows, tracks) = parse_grid_sizing(s);
                if rows > 0 {
                    al.grid_rows = rows;
                    al.grid_row_tracks = tracks;
                }
            }
            if let Some(c) = set.get("gridColumns").and_then(Value::as_u64) {
                al.grid_columns = c as u32;
            }
            if let Some(r) = set.get("gridRows").and_then(Value::as_u64) {
                al.grid_rows = r as u32;
            }
            if let Some(s) = fstr(set, "gridAutoTracks") {
                al.grid_auto_tracks = parse_grid_auto_tracks(s);
            }
        }
        if let Some(al) = fp.auto_layout.as_mut() {
            let col_tracks: Vec<&str> = farr(set, "_gridColumnTrackIds").iter().filter_map(Value::as_str).collect();
            if !col_tracks.is_empty() {
                if set.get("gridColumnsSizing").is_none() {
                    if let (Some((old_tracks, _)), Some(old_ids)) = (&prev_tracks, self.grid_col_track_ids.get(&id)) {
                        al.grid_col_tracks = permute_tracks_by_ids(old_tracks, old_ids, &col_tracks);
                    }
                }
                self.grid_col_track_ids.insert(id, col_tracks.into_iter().map(String::from).collect());
            }
            let row_tracks: Vec<&str> = farr(set, "_gridRowTrackIds").iter().filter_map(Value::as_str).collect();
            if !row_tracks.is_empty() {
                if set.get("gridRowsSizing").is_none() {
                    if let (Some((_, old_tracks)), Some(old_ids)) = (&prev_tracks, self.grid_row_track_ids.get(&id)) {
                        al.grid_row_tracks = permute_tracks_by_ids(old_tracks, old_ids, &row_tracks);
                    }
                }
                self.grid_row_track_ids.insert(id, row_tracks.into_iter().map(String::from).collect());
            }
        }
    }

    fn inherit_grid_auto_layout(&mut self, inst: NodeId, comp: NodeId) {
        if !self.no_auto_layout.contains(&inst) {
            let comp_grid_al =
                self.doc.get(comp).and_then(|n| n.kind.frame_props()).and_then(|fp| fp.auto_layout.clone()).filter(|al| al.direction == LayoutDirection::Grid);
            if let Some(comp_al) = comp_grid_al {
                let comp_ids = (self.grid_col_track_ids.get(&comp), self.grid_row_track_ids.get(&comp));
                let inst_ids = (self.grid_col_track_ids.get(&inst), self.grid_row_track_ids.get(&inst));
                if let Some(fp) = self.doc.get_mut(inst).and_then(|n| n.kind.frame_props_mut()) {
                    // An instance without a grid of its own takes the component grid with unsized tracks, so
                    // both cases below fill the sizes the same way.
                    let own = fp.auto_layout.get_or_insert_with(|| AutoLayout {
                        grid_col_tracks: GridTracks::default(),
                        grid_row_tracks: GridTracks::default(),
                        ..comp_al.clone()
                    });
                    if own.direction == LayoutDirection::Grid {
                        inherit_track_sizes(&mut own.grid_col_tracks, &comp_al.grid_col_tracks, comp_ids.0, inst_ids.0);
                        inherit_track_sizes(&mut own.grid_row_tracks, &comp_al.grid_row_tracks, comp_ids.1, inst_ids.1);
                    }
                }
            }
            if let Some(ids) = self.grid_col_track_ids.get(&comp).cloned() {
                self.grid_col_track_ids.entry(inst).or_insert(ids);
            }
            if let Some(ids) = self.grid_row_track_ids.get(&comp).cloned() {
                self.grid_row_track_ids.entry(inst).or_insert(ids);
            }
        }
    }

    /// Deep-copies the component's children under an empty instance.
    fn expand_instance(&mut self, inst: NodeId, comp: NodeId) -> Result<(), FigError> {
        if !self.doc.get(inst).map(|n| n.children.is_empty()).unwrap_or(false) || self.doc.is_ancestor(comp, inst) || comp == inst {
            return Ok(());
        }
        let kids = self.doc.get(comp).map(|n| n.children.clone()).unwrap_or_default();
        if !kids.is_empty() && (self.budget_exhausted || self.cloned_nodes >= self.clone_budget_total) {
            self.budget_exhausted = true;
            self.unexpanded_instances.insert(inst);
            return Ok(());
        }
        self.inherit_grid_auto_layout(inst, comp);
        let fast_clone = self.rest_overrides.is_empty() && self.doc.nodes.len() >= 10_000;
        let prefix = if fast_clone { String::new() } else { self.doc.get(inst).and_then(|n| n.source_id.clone()).unwrap_or_default() };
        let has_col_anchors = !self.col_anchor_guids.is_empty();
        let has_row_anchors = !self.row_anchor_guids.is_empty();
        let has_col_tracks = !self.grid_col_track_ids.is_empty();
        let has_row_tracks = !self.grid_row_track_ids.is_empty();
        let has_no_auto_layout = !self.no_auto_layout.is_empty();
        let has_copy_sids = !self.copy_run_sids.is_empty();
        let has_layer_decorations = !self.copy_layer_decoration.is_empty();
        let mut budget = PER_INSTANCE_CLONE_BUDGET;
        let mut inst_children: Vec<NodeId> = Vec::with_capacity(kids.len());
        let mut staged: Vec<Node> = Vec::new();
        // Pre-order on an explicit stack: a component of any depth is copied completely without recursion.
        let mut stack: Vec<(NodeId, Option<usize>)> = kids.into_iter().rev().map(|k| (k, None)).collect();
        while let Some((src, parent_idx)) = stack.pop() {
            if self.cloned_nodes >= self.clone_budget_total {
                self.budget_exhausted = true;
                for p_idx in std::iter::once(parent_idx).chain(stack.iter().map(|&(_, p)| p)).flatten() {
                    let p_node = &staged[p_idx];
                    if matches!(p_node.kind, NodeKind::Instance { component: Some(_), .. }) && p_node.children.is_empty() {
                        self.unexpanded_instances.insert(p_node.id);
                    }
                }
                break;
            }
            if budget == 0 {
                break;
            }
            budget -= 1;
            let copy = self.doc.get(src).cloned();
            let Some(mut n) = copy else { continue };
            let orig_children = std::mem::take(&mut n.children);
            let id = match self.fresh_id() {
                Ok(id) => id,
                Err(e) => {
                    if let Some(p) = self.doc.nodes.get_mut(&inst) {
                        p.children.extend(inst_children);
                    }
                    for node in staged {
                        self.doc.nodes.insert(node.id, node);
                    }
                    return Err(e);
                }
            };
            self.cloned_nodes += 1;
            let parent = match parent_idx {
                Some(idx) => staged[idx].id,
                None => inst,
            };
            n.id = id;
            n.parent = Some(parent);
            if !self.unexpanded_instances.is_empty() && self.unexpanded_instances.contains(&src) {
                self.unexpanded_instances.insert(id);
            }
            if fast_clone {
                // what decides how a resize treats the baked stroke stays with the clone
                n.fig_metadata.retain(|k, _| matches!(k.as_str(), "strokeCap" | STROKE_CAP_SITE_KEY | "brushType"));
                if let Some(sid) = n.source_id.take() {
                    self.override_keys.entry(src).or_insert_with(|| std::sync::Arc::from(sid.rsplit(';').next().unwrap_or(&sid)));
                }
            } else {
                n.source_id = n.source_id.as_ref().map(|s| format!("I{prefix};{s}"));
                if let Some(k) = self.override_keys.get(&src).cloned() {
                    self.override_keys.insert(id, k);
                }
            }
            if has_col_anchors {
                if let Some(g) = self.col_anchor_guids.get(&src).cloned() {
                    self.col_anchor_guids.insert(id, g);
                }
            }
            if has_row_anchors {
                if let Some(g) = self.row_anchor_guids.get(&src).cloned() {
                    self.row_anchor_guids.insert(id, g);
                }
            }
            if has_col_tracks {
                if let Some(ids) = self.grid_col_track_ids.get(&src).cloned() {
                    self.grid_col_track_ids.insert(id, ids);
                }
            }
            if has_row_tracks {
                if let Some(ids) = self.grid_row_track_ids.get(&src).cloned() {
                    self.grid_row_track_ids.insert(id, ids);
                }
            }
            if has_copy_sids {
                if let Some(sids) = self.copy_run_sids.get(&src).cloned() {
                    self.copy_run_sids.insert(id, sids);
                }
            }
            if has_layer_decorations {
                if let Some(&d) = self.copy_layer_decoration.get(&src) {
                    self.copy_layer_decoration.insert(id, d);
                }
            }
            if has_no_auto_layout && self.no_auto_layout.contains(&src) {
                self.no_auto_layout.insert(id);
            }
            n.component.source = Some(src);
            n.component.overrides.clear();
            n.component.grid_align_overrides = [false, false];
            n.component.layout_cleared = false;
            n.component.props.clear();
            n.component.slot_configs.clear();
            n.component.prop_default_variables.clear();
            n.component.expose_nested_instances = false;
            n.component.imported_layout = None;
            let container = n.kind.is_container();
            match parent_idx {
                Some(idx) => staged[idx].children.push(id),
                None => inst_children.push(id),
            }
            let my_idx = staged.len();
            staged.push(n);
            if container {
                stack.extend(orig_children.into_iter().rev().map(|c| (c, Some(my_idx))));
            }
        }
        if let Some(p) = self.doc.nodes.get_mut(&inst) {
            p.children.extend(inst_children);
        }
        for node in staged {
            self.doc.nodes.insert(node.id, node);
        }
        if !self.scales.contains_key(&inst) {
            let old = self.doc.get(comp).map(|n| n.size).unwrap_or_default();
            let new = self.doc.get(inst).map(|n| n.size).unwrap_or_default();
            if (new.x - old.x).abs() > 1e-4 || (new.y - old.y).abs() > 1e-4 {
                self.apply_instance_constraints(inst, old, new, MAX_TREE_DEPTH);
            }
        }
        Ok(())
    }

    /// Applies horizontal and vertical [`Constraint`]s to the children of a
    /// resized instance container (`old` -> `new`) before instance overrides
    /// and `derivedSymbolData` run.
    fn apply_instance_constraints(&mut self, parent: NodeId, old: Vec2, new: Vec2, depth: usize) {
        for (c, new_transform, new_size) in designos_doc::plan_constraint_pass(&self.doc, parent, old, new, depth) {
            if let Some(km) = self.doc.get_mut(c) {
                designos_doc::apply_constrained_geometry(km, new_transform, new_size);
            }
        }
    }

    fn override_key_of(&self, mut id: NodeId) -> Option<&std::sync::Arc<str>> {
        for _ in 0..64 {
            if let Some(k) = self.override_keys.get(&id) {
                return Some(k);
            }
            let src = self.doc.get(id).and_then(|n| n.component.source)?;
            if src == id {
                return None;
            }
            id = src;
        }
        None
    }

    fn resize_override_node(&mut self, id: NodeId, sz: Vec2, has_fill_geo: bool, has_stroke_geo: bool, skip_geo: bool, explicitly_sized: &mut HashSet<NodeId>) {
        let keeps_outline = |n: &Node| match n.kind {
            NodeKind::Vector { .. } | NodeKind::BooleanOp(_) => true,
            NodeKind::Line => {
                let dashed = !n.stroke.dashes.is_empty() && n.stroke.dashes.iter().all(|d| *d >= 0.0) && n.stroke.dashes.iter().sum::<f32>() > 0.0;
                !dashed && n.size.x > 1e-3 && !n.stroke.cap.is_arrow() && !n.fig_metadata.contains_key("strokeCap")
            }
            _ => false,
        };
        explicitly_sized.insert(id);
        let Some((old_size, old_transform, preserves_outline, is_container)) =
            self.doc.get(id).map(|n| (n.size, n.transform, keeps_outline(n), n.kind.is_container()))
        else {
            return;
        };
        let size_changed = (old_size.x - sz.x).abs() > 1e-4 || (old_size.y - sz.y).abs() > 1e-4;
        if !size_changed {
            if let Some(n) = self.doc.get_mut(id) {
                n.size = sz;
            }
            return;
        }
        if let Some(n) = self.doc.get_mut(id) {
            if !preserves_outline {
                if !has_fill_geo || skip_geo {
                    n.fill_geometry = None;
                }
                if !has_stroke_geo || skip_geo {
                    n.drop_stroke_outline();
                }
            }
            designos_doc::apply_constrained_geometry(n, old_transform, sz);
        }
        if is_container {
            for (c, new_transform, new_size) in designos_doc::plan_constraint_pass(&self.doc, id, old_size, sz, MAX_TREE_DEPTH) {
                if explicitly_sized.contains(&c) {
                    continue;
                }
                if let Some(km) = self.doc.get_mut(c) {
                    if self.large_file && !keeps_outline(km) {
                        km.fill_geometry = None;
                        km.drop_stroke_outline();
                    }
                    designos_doc::apply_constrained_geometry(km, new_transform, new_size);
                }
            }
        }
    }

    /// Applies `.fig` `symbolOverrides` and then `derivedSymbolData` to the
    /// instance's copied subtree.
    fn apply_overrides(&mut self, inst: NodeId, targets: &BTreeMap<NodeId, NodeId>, done: &mut BTreeSet<NodeId>) -> Result<(), FigError> {
        self.mark_stored_layout_candidate(inst);
        let Some(mut ov) = self.overrides.remove(&inst) else { return Ok(()) };
        let mut subtree_maps: HashMap<NodeId, HashMap<String, NodeId>> = HashMap::new();
        let mut explicitly_sized: HashSet<NodeId> = HashSet::new();
        for e in &ov.set {
            if let Some(t) = self.resolve_path_cached(inst, &e.path, &mut subtree_maps) {
                if self.apply_override(t, &e.set, false, targets, done, &mut explicitly_sized)? {
                    subtree_maps.clear();
                }
            }
        }
        // Figma's computed results for resized instances win over the raw overrides.
        // Apply shallowest paths first so parent container resizes propagate
        // constraints before child-specific derived sizes/geometries run.
        ov.derived.sort_by_key(|e| e.path.len());
        for e in &ov.derived {
            if let Some(t) = self.resolve_path_cached(inst, &e.path, &mut subtree_maps) {
                let _ = self.apply_override(t, &e.set, true, targets, done, &mut explicitly_sized)?;
            }
        }
        ov.fast_derived.sort_by_key(|d| d.path.len());
        for d in &ov.fast_derived {
            if let Some(t) = self.resolve_path_cached(inst, &d.path, &mut subtree_maps) {
                self.apply_fast_derived(t, d, &mut explicitly_sized);
            }
        }
        // Last, so each text is taken as the overrides, the scale and the derived sizes left it.
        for e in &ov.texts {
            if let Some(t) = self.resolve_path_cached(inst, &e.path(), &mut subtree_maps) {
                self.attach_nested_text(t, &e.span);
            }
        }
        Ok(())
    }

    /// Gives the copy of a text inside an instance the data Figma stored for it in the instance's `derivedSymbolData`, so an
    /// override, a swapped main or a scale that made the copy differ from the component's own text no longer shapes it.
    ///
    /// The geometry is built for the copy as it stands (the snapshot is the copy's own text and size), so it draws until the
    /// copy is edited. A copy that already matches data it holds, the component's, keeps it and adds nothing; data that
    /// the renderer must not draw for this copy (another size, another font, a truncation) leaves the copy as it is.
    fn attach_nested_text(&mut self, id: NodeId, span: &std::sync::Arc<crate::stored_text_import::NestedSpan>) {
        let Some(node) = self.doc.get_mut(id) else { return };
        if !matches!(node.kind, NodeKind::Text(_)) {
            return;
        }
        let held = node.fig_text_geometry.as_ref();
        if held.is_some_and(|g| g.fallback.is_none() && g.matches(node)) {
            return;
        }
        // a copy whose override rebuilt its runs has the ids of that override; one that keeps the main's runs has the main's
        let sids: &[u32] = self.copy_run_sids.get(&id).map_or_else(|| held.map_or(&[][..], |g| &g.run_sids[..]), Vec::as_slice);
        if let Some(geometry) = span.geometry_for(node, sids, self.blobs) {
            node.fig_text_geometry = Some(geometry);
        }
    }

    /// Requests a stored-geometry record (see [`designos_doc::record_imported_layouts`]) for instance `inst` when the
    /// file stores derived geometry for it. Called before its overrides are applied, while they are still held.
    fn mark_stored_layout_candidate(&mut self, inst: NodeId) {
        if self.overrides.get(&inst).is_some_and(|o| !o.derived.is_empty() || !o.fast_derived.is_empty()) {
            if let Some(n) = self.doc.get_mut(inst) {
                n.component.imported_layout = Some(ImportedLayout::REQUESTED);
            }
        }
    }

    fn apply_fast_derived(&mut self, id: NodeId, d: &crate::fig::FastDerivedEntry, explicitly_sized: &mut HashSet<NodeId>) {
        let skip_geo = match self.doc.get(id).map(|n| &n.kind) {
            Some(
                NodeKind::Text(_)
                | NodeKind::Sticky(_)
                | NodeKind::ShapeWithText(_)
                | NodeKind::Connector(_)
                | NodeKind::Stamp { .. }
                | NodeKind::Frame(_)
                | NodeKind::Component(_)
                | NodeKind::ComponentSet(_)
                | NodeKind::Instance { .. }
                | NodeKind::Section
                | NodeKind::Rectangle,
            ) => true,
            Some(_) => false,
            None => return,
        };
        let mut fill_geo = (!skip_geo)
            .then(|| {
                d.fill_geometry.as_ref().map(|arr| {
                    arr.iter()
                        .filter_map(|&(idx, odd)| {
                            if let Some(cached) = self.blob_cache.get(&(idx, odd)) {
                                return Some(cached.clone());
                            }
                            let blob = self.blobs.get(idx)?;
                            let parsed = crate::fig::commands_blob_to_path(blob, odd);
                            if parsed.cmds.is_empty() {
                                None
                            } else {
                                self.blob_cache.insert((idx, odd), parsed.clone());
                                Some(parsed)
                            }
                        })
                        .collect::<Vec<Path>>()
                })
            })
            .flatten();
        let stroke_geo = (!skip_geo)
            .then(|| {
                d.stroke_geometry.as_ref().map(|arr| {
                    arr.iter()
                        .filter_map(|&(idx, odd)| {
                            if let Some(cached) = self.blob_cache.get(&(idx, odd)) {
                                return Some(cached.clone());
                            }
                            let blob = self.blobs.get(idx)?;
                            let parsed = crate::fig::commands_blob_to_path(blob, odd);
                            if parsed.cmds.is_empty() {
                                None
                            } else {
                                self.blob_cache.insert((idx, odd), parsed.clone());
                                Some(parsed)
                            }
                        })
                        .collect::<Vec<Path>>()
                })
            })
            .flatten();
        if let Some(sz) = d.size {
            self.resize_override_node(id, sz, d.fill_geometry.is_some(), d.stroke_geometry.is_some(), skip_geo, explicitly_sized);
        }
        let Some(n) = self.doc.get_mut(id) else { return };
        if let Some(t) = d.transform {
            n.transform = t;
        }
        let has_derived_fill = fill_geo.as_ref().is_some_and(|g| !g.is_empty());
        if let Some(g) = fill_geo.take().filter(|g| !g.is_empty()) {
            if let NodeKind::Vector { paths, network } = &mut n.kind {
                *paths = g;
                *network = None;
                n.fill_geometry = None;
            } else {
                n.fill_geometry = Some(g);
            }
        }
        if let Some(g) = stroke_geo.filter(|g| !g.is_empty()) {
            if !has_derived_fill && n.fill_geometry.is_none() {
                if let NodeKind::Vector { paths, .. } = &mut n.kind {
                    paths.clone_from(&g);
                }
            }
            n.stroke_geometry = Some(g);
            n.stamp_stroke_geometry();
        }
    }

    fn source_tail_of(&self, mut id: NodeId) -> Option<&str> {
        for _ in 0..64 {
            let n = self.doc.get(id)?;
            if let Some(s) = n.source_id.as_deref() {
                let tail = s.rsplit(';').next().unwrap_or(s);
                if !tail.is_empty() {
                    return Some(tail);
                }
            }
            let src = n.component.source?;
            if src == id {
                return None;
            }
            id = src;
        }
        None
    }

    fn node_matches(&self, c: NodeId, g: &str) -> bool {
        if let Some(k) = self.override_key_of(c) {
            if &**k == g {
                return true;
            }
        }
        self.source_tail_of(c) == Some(g)
    }

    fn build_subtree_lookup(&self, root: NodeId) -> HashMap<String, NodeId> {
        let mut map = HashMap::new();
        let Some(node) = self.doc.get(root) else { return map };
        for &c in &node.children {
            let ok = self.override_key_of(c);
            if let Some(k) = ok {
                if !map.contains_key(&**k) {
                    map.insert(k.to_string(), c);
                }
            }
            if let Some(tail) = self.source_tail_of(c) {
                if ok.map(|x| &**x) != Some(tail) && !map.contains_key(tail) {
                    map.insert(tail.to_string(), c);
                }
            }
        }
        let mut stack: Vec<NodeId> = Vec::new();
        for &c in node.children.iter().rev() {
            if let Some(cn) = self.doc.get(c) {
                stack.extend(cn.children.iter().rev().copied());
            }
        }
        while let Some(n) = stack.pop() {
            let Some(nn) = self.doc.get(n) else { continue };
            let ok = self.override_key_of(n);
            if let Some(k) = ok {
                if !map.contains_key(&**k) {
                    map.insert(k.to_string(), n);
                }
            }
            if let Some(tail) = self.source_tail_of(n) {
                if ok.map(|x| &**x) != Some(tail) && !map.contains_key(tail) {
                    map.insert(tail.to_string(), n);
                }
            }
            stack.extend(nn.children.iter().rev().copied());
        }
        map
    }

    /// Walks a `guidPath` (ids of the nodes inside the component, outermost
    /// first) down from the instance. Clone source ids look like
    /// `I<instance>;<original>`; only the part after the last `;` identifies the
    /// original node.
    fn resolve_path_cached<S: AsRef<str>>(&self, inst: NodeId, path: &[S], subtree_maps: &mut HashMap<NodeId, HashMap<String, NodeId>>) -> Option<NodeId> {
        let mut cur = inst;
        for g_ref in path {
            let g = g_ref.as_ref();
            let node = self.doc.get(cur)?;
            let found = if let Some(map) = subtree_maps.get(&cur) {
                map.get(g).copied()
            } else if let Some(c) = node.children.iter().copied().find(|c| self.node_matches(*c, g)) {
                Some(c)
            } else {
                let map = subtree_maps.entry(cur).or_insert_with(|| self.build_subtree_lookup(cur));
                map.get(g).copied()
            };
            cur = match found {
                Some(f) => f,
                None if cur == inst && (self.node_matches(inst, g) || node.component.source.is_some_and(|src| self.node_matches(src, g))) => inst,
                None => return None,
            };
        }
        Some(cur)
    }

    /// Applies partial REST node fields to an existing node. `derived_only`
    /// restricts to size, transform and geometry. Returns true if a nested
    /// instance swap took place.
    fn apply_override(
        &mut self,
        id: NodeId,
        set: &Value,
        derived_only: bool,
        targets: &BTreeMap<NodeId, NodeId>,
        done: &mut BTreeSet<NodeId>,
        explicitly_sized: &mut HashSet<NodeId>,
    ) -> Result<bool, FigError> {
        let mut swapped = false;
        if !derived_only {
            // Studio's own record of a nested copy's own variant bindings (a carrier entry, see `fig_export::carrier`).
            if let Some(names) = set.get("ownVariantBindings").and_then(Value::as_array) {
                if let Some(n) = self.doc.get_mut(id) {
                    n.component.own_variant_bindings = names.iter().filter_map(Value::as_str).map(String::from).collect();
                }
            }
            // The bound variant properties picked by hand on this nested copy, from the same kind of carrier entry.
            if let Some(names) = set.get("variantPicks").and_then(Value::as_array) {
                if let Some(n) = self.doc.get_mut(id) {
                    n.component.variant_picks = names.iter().filter_map(Value::as_str).map(String::from).collect();
                }
            }
            if set.get("name").is_some() {
                if let Some(n) = self.doc.get_mut(id) {
                    n.component.overrides.insert(OverrideField::Name);
                }
            }
            if let Some(cid) = fstr(set, "componentId") {
                if let Some(&target_comp) = self.ids.get(cid) {
                    self.swap_nested(id, target_comp, targets, done)?;
                    swapped = true;
                }
            }
        }
        let parent_dir = self
            .doc
            .get(id)
            .and_then(|n| n.parent)
            .and_then(|p| self.doc.get(p))
            .and_then(|p| p.kind.frame_props())
            .and_then(|f| f.auto_layout.as_ref())
            .map(|a| a.direction);
        if !derived_only && set.get("layoutMode").is_none() && !self.no_auto_layout.contains(&id) {
            self.inherit_auto_layout_for_partial_override(id, set);
        }
        let keep = |k: &str| !derived_only || matches!(k, "size" | "relativeTransform" | "fillGeometry" | "strokeGeometry");
        let has = |k: &str| keep(k) && set.get(k).is_some();
        let Some(skip_geo) = self.doc.get(id).map(|n| {
            matches!(n.kind, NodeKind::Text(_) | NodeKind::Sticky(_) | NodeKind::ShapeWithText(_) | NodeKind::Connector(_) | NodeKind::Stamp { .. })
                || (self.large_file
                    && matches!(
                        n.kind,
                        NodeKind::Frame(_)
                            | NodeKind::Component(_)
                            | NodeKind::ComponentSet(_)
                            | NodeKind::Instance { .. }
                            | NodeKind::Section
                            | NodeKind::Rectangle
                    ))
        }) else {
            return Ok(swapped);
        };
        if has("size") {
            if let Some(sz) = set.get("size").and_then(vec2) {
                self.resize_override_node(id, sz, has("fillGeometry"), has("strokeGeometry"), skip_geo, explicitly_sized);
            }
        }
        let Some(n) = self.doc.get_mut(id) else { return Ok(swapped) };
        let is_vec_or_bool = matches!(n.kind, NodeKind::Vector { .. } | NodeKind::BooleanOp(_));
        if has("relativeTransform") {
            if let Some(t) = set.get("relativeTransform").and_then(parse_transform) {
                n.transform = t;
            }
        }
        let mut has_derived_fill = false;
        if has("fillGeometry") && !skip_geo {
            let g = parse_geometry_cached(farr(set, "fillGeometry"), &mut self.path_cache, &mut self.blob_cache, self.blobs);
            if !g.is_empty() {
                has_derived_fill = true;
                if let NodeKind::Vector { paths, network } = &mut n.kind {
                    if self.large_file {
                        *paths = g;
                        *network = None;
                        n.fill_geometry = None;
                    } else {
                        *paths = g.clone();
                        // the new outline replaces what the network described
                        *network = None;
                        n.fill_geometry = Some(g);
                    }
                } else {
                    n.fill_geometry = Some(g);
                }
            } else {
                n.fill_geometry = None;
            }
        }
        if has("strokeGeometry") && !skip_geo {
            let g = parse_geometry_cached(farr(set, "strokeGeometry"), &mut self.path_cache, &mut self.blob_cache, self.blobs);
            if !g.is_empty() {
                if !has_derived_fill && n.fill_geometry.is_none() {
                    if let NodeKind::Vector { paths, .. } = &mut n.kind {
                        paths.clone_from(&g);
                    }
                }
                n.stroke_geometry = Some(g);
                n.stamp_stroke_geometry();
            } else {
                n.drop_stroke_outline();
            }
        }
        if derived_only {
            return Ok(swapped);
        }
        let is_text = matches!(n.kind, NodeKind::Text(_));
        if let Some(obj) = set.as_object() {
            for k in obj.keys() {
                if let Some(of) = override_field(k, is_text) {
                    n.component.overrides.insert(of);
                }
            }
        }
        if let Some(s) = fstr(set, "name") {
            n.name = s.to_string();
        }
        if let Some(lvl) = set.get("overrideLevel").and_then(Value::as_i64) {
            n.component.override_level = Some(lvl as i32);
        }
        if let Some(ds) = fstr(set, "detachedSymbolId").filter(|s| !s.is_empty()) {
            n.detached_symbol_id = Some(ds.to_string());
            n.component.detached_symbol_id = Some(ds.to_string());
        }
        if let Some(b) = fbool(set, "visible") {
            n.visible = b;
        }
        if let Some(b) = fbool(set, "locked") {
            n.locked = b;
        }
        if let Some(b) = fbool(set, "preserveRatio").or_else(|| fbool(set, "lockAspect")) {
            n.lock_aspect = b;
        }
        if let Some(o) = fnum(set, "opacity") {
            n.opacity = o;
        }
        if let Some(b) = fstr(set, "blendMode") {
            n.blend = blend(b);
        }
        if let Some(b) = fbool(set, "isMask") {
            n.is_mask = b;
        }
        if let Some(mt) = fstr(set, "maskType").and_then(parse_mask_type) {
            n.mask_type = mt;
        } else if let Some(b) = fbool(set, "isMaskOutline") {
            n.mask_type = if b { MaskType::Vector } else { MaskType::Alpha };
        }
        if set.get("fills").is_some() {
            n.variables.bindings.retain(|k, _| !k.starts_with("fills/"));
            let fills = parse_paints(set.get("fills"));
            match &mut n.kind {
                NodeKind::Text(t) => t.style.fills = fills,
                _ => n.fills = fills,
            }
        }
        if set.get("strokes").is_some() {
            n.variables.bindings.retain(|k, _| !k.starts_with("strokes/"));
            n.stroke.paints = parse_paints(set.get("strokes"));
        }
        if set.get("effects").is_some() {
            n.variables.bindings.retain(|k, _| !k.starts_with("effects/"));
            n.effects = farr(set, "effects").iter().filter_map(parse_effect).collect();
        }
        if set.get("boundVariables").is_some() || set.get("explicitVariableModes").is_some() {
            let ov_vars = crate::variables::parse_node_variables(set);
            n.variables.bindings.extend(ov_vars.bindings);
            n.variables.modes.extend(ov_vars.modes);
        }
        if let Some(w) = fnum(set, "strokeWeight") {
            n.stroke.weight = w;
            if !has("strokeGeometry") {
                n.drop_stroke_outline();
            }
        }
        if let Some(iw) = set.get("individualStrokeWeights") {
            let prev = n.stroke.side_weights;
            let from_fig = fbool(iw, "fromFig") == Some(true);
            match fbool(iw, "independent") {
                Some(false) => {
                    n.stroke.side_weights = None;
                }
                Some(true) => {
                    let sw = n.stroke.side_weights.get_or_insert([0.0; 4]);
                    for (i, k) in ["top", "right", "bottom", "left"].iter().enumerate() {
                        if let Some(v) = fnum(iw, k) {
                            sw[i] = v;
                        }
                    }
                }
                None => {
                    if !from_fig {
                        n.stroke.side_weights.get_or_insert([0.0; 4]);
                    }
                    if let Some(sw) = n.stroke.side_weights.as_mut() {
                        for (i, k) in ["top", "right", "bottom", "left"].iter().enumerate() {
                            if let Some(v) = fnum(iw, k) {
                                sw[i] = v;
                            }
                        }
                    }
                }
            }
            if n.stroke.side_weights != prev && !has("strokeGeometry") {
                n.drop_stroke_outline();
            }
        }
        if let Some(a) = fstr(set, "strokeAlign") {
            n.stroke.align = match a {
                "CENTER" => StrokeAlign::Center,
                "OUTSIDE" => StrokeAlign::Outside,
                _ => StrokeAlign::Inside,
            };
        }
        if let Some(c) = fstr(set, "strokeCap") {
            n.stroke.cap = crate::vecnet::cap_from(c).unwrap_or(StrokeCap::None);
            if !has("strokeGeometry") {
                n.drop_stroke_outline();
            }
        }
        if let Some(j) = fstr(set, "strokeJoin") {
            n.stroke.join = match j {
                "BEVEL" => StrokeJoin::Bevel,
                "ROUND" => StrokeJoin::Round,
                _ => StrokeJoin::Miter,
            };
            if !has("strokeGeometry") {
                n.drop_stroke_outline();
            }
        }
        if let Some(m) = fnum(set, "strokeMiterLimit") {
            n.stroke.miter_limit = m.max(1.0);
        } else if let Some(deg) = fnum(set, "strokeMiterAngle") {
            let rad = (deg * 0.5).to_radians();
            if rad > 1e-4 {
                n.stroke.miter_limit = (1.0 / rad.sin()).clamp(1.0, 100.0);
            }
        }
        if set.get("strokeDashes").is_some() {
            n.stroke.dashes = farr(set, "strokeDashes").iter().filter_map(num).collect();
            if !has("strokeGeometry") {
                n.drop_stroke_outline();
            }
        }
        if has("strokeGeometry") && !skip_geo {
            n.stamp_stroke_geometry();
        }
        if let (NodeKind::Ellipse(arc), Some(a)) = (&mut n.kind, set.get("arcData").filter(|_| keep("arcData"))) {
            // an overridden ring or pie: only the keys the override carries replace the main component's arc
            arc.start = fnum(a, "startingAngle").unwrap_or(arc.start);
            arc.end = fnum(a, "endingAngle").unwrap_or(arc.end);
            arc.inner_radius = fnum(a, "innerRadius").unwrap_or(arc.inner_radius);
            if !has("fillGeometry") {
                n.fill_geometry = None;
            }
            if !has("strokeGeometry") {
                n.drop_stroke_outline();
            }
        }
        if let Some(r) = set.get("rectangleCornerRadii").and_then(Value::as_array).filter(|a| a.len() == 4) {
            for (i, x) in r.iter().enumerate() {
                n.corner_radii[i] = num(x).unwrap_or(0.0);
            }
            if !is_vec_or_bool && !has("fillGeometry") {
                n.fill_geometry = None;
            }
        } else if let Some(r) = fnum(set, "cornerRadius") {
            n.corner_radii = [r; 4];
            if !is_vec_or_bool && !has("fillGeometry") {
                n.fill_geometry = None;
            }
        }
        if !derived_only {
            self.apply_frame_layout_override(id, set);
        }
        let Some(n) = self.doc.get_mut(id) else { return Ok(swapped) };
        let non_fill_sizing = |kind: &NodeKind, dir_h: bool| -> Sizing {
            match kind {
                NodeKind::Text(t) => match t.auto_resize {
                    TextAutoResize::WidthAndHeight => Sizing::Hug,
                    TextAutoResize::Height if !dir_h => Sizing::Hug,
                    _ => Sizing::Fixed,
                },
                k => k.frame_props().and_then(|f| f.auto_layout.as_ref()).map_or(Sizing::Fixed, |al| al.sizing_along(dir_h)),
            }
        };
        if let Some((prim_h, prim_sz, counter_sz)) =
            n.kind.frame_props().and_then(|fp| fp.auto_layout.as_ref()).map(|al| (al.primary_is_horizontal(), al.primary_sizing, al.counter_sizing))
        {
            if set.get("primaryAxisSizingMode").is_some() {
                let slot = if prim_h { &mut n.layout_child.horizontal } else { &mut n.layout_child.vertical };
                if *slot != Sizing::Fill {
                    *slot = prim_sz;
                }
            }
            if set.get("counterAxisSizingMode").is_some() {
                let slot = if prim_h { &mut n.layout_child.vertical } else { &mut n.layout_child.horizontal };
                if *slot != Sizing::Fill {
                    *slot = counter_sz;
                }
            }
        }
        if let Some(g) = fnum(set, "layoutGrow") {
            n.layout_child.grow = g;
            if g > 0.0 {
                match parent_dir {
                    Some(LayoutDirection::Horizontal | LayoutDirection::Grid) => n.layout_child.horizontal = Sizing::Fill,
                    Some(LayoutDirection::Vertical) => n.layout_child.vertical = Sizing::Fill,
                    None => {}
                }
            } else {
                match parent_dir {
                    Some(LayoutDirection::Horizontal | LayoutDirection::Grid) if n.layout_child.horizontal == Sizing::Fill => {
                        n.layout_child.horizontal = non_fill_sizing(&n.kind, true);
                    }
                    Some(LayoutDirection::Vertical) if n.layout_child.vertical == Sizing::Fill => {
                        n.layout_child.vertical = non_fill_sizing(&n.kind, false);
                    }
                    _ => {}
                }
            }
        }
        if let Some(a) = fstr(set, "layoutAlign") {
            n.layout_child.align_self = parse_align_self(Some(a));
            if a == "STRETCH" {
                match parent_dir {
                    Some(LayoutDirection::Horizontal | LayoutDirection::Grid) => n.layout_child.vertical = Sizing::Fill,
                    Some(LayoutDirection::Vertical) => n.layout_child.horizontal = Sizing::Fill,
                    None => {}
                }
            } else {
                match parent_dir {
                    Some(LayoutDirection::Horizontal | LayoutDirection::Grid) if n.layout_child.vertical == Sizing::Fill => {
                        n.layout_child.vertical = non_fill_sizing(&n.kind, false);
                    }
                    Some(LayoutDirection::Vertical) if n.layout_child.horizontal == Sizing::Fill => {
                        n.layout_child.horizontal = non_fill_sizing(&n.kind, true);
                    }
                    _ => {}
                }
            }
        }
        if let Some(p) = fstr(set, "layoutPositioning") {
            n.layout_child.absolute = p == "ABSOLUTE";
        }
        for (idx, key) in [(0, "stackChildMarginTop"), (1, "stackChildMarginRight"), (2, "stackChildMarginBottom"), (3, "stackChildMarginLeft")] {
            if let Some(m) = fnum(set, key) {
                n.layout_child.margin[idx] = m;
            }
        }
        if let Some(c) = set.get("gridColumnAnchorIndex").and_then(Value::as_u64) {
            n.layout_child.grid_column = Some(c as u16);
            if let Some(g) = fstr(set, "_gridColumnAnchorGuid") {
                self.col_anchor_guids.insert(id, g.to_string());
            } else {
                self.col_anchor_guids.remove(&id);
            }
        }
        if let Some(r) = set.get("gridRowAnchorIndex").and_then(Value::as_u64) {
            n.layout_child.grid_row = Some(r as u16);
            if let Some(g) = fstr(set, "_gridRowAnchorGuid") {
                self.row_anchor_guids.insert(id, g.to_string());
            } else {
                self.row_anchor_guids.remove(&id);
            }
        }
        if let Some(c) = set.get("gridColumnSpan").and_then(Value::as_u64) {
            n.layout_child.col_span = (c as u16).max(1);
        }
        if let Some(r) = set.get("gridRowSpan").and_then(Value::as_u64) {
            n.layout_child.row_span = (r as u16).max(1);
        }
        if let Some(a) = fstr(set, "gridChildHorizontalAlign").and_then(parse_grid_child_align) {
            n.layout_child.grid_align_h = a;
            n.component.grid_align_overrides[0] = true;
        }
        if let Some(a) = fstr(set, "gridChildVerticalAlign").and_then(parse_grid_child_align) {
            n.layout_child.grid_align_v = a;
            n.component.grid_align_overrides[1] = true;
        }
        if let Some(h) = fstr(set, "layoutSizingHorizontal") {
            n.layout_child.horizontal = match h {
                "FILL" => Sizing::Fill,
                "HUG" => Sizing::Hug,
                _ => Sizing::Fixed,
            };
        }
        if let Some(v) = fstr(set, "layoutSizingVertical") {
            n.layout_child.vertical = match v {
                "FILL" => Sizing::Fill,
                "HUG" => Sizing::Hug,
                _ => Sizing::Fixed,
            };
        }
        apply_paint_style_links(n, set);
        apply_effect_style_link(n, set);
        apply_text_style_link(n, set);
        // A layer-level decoration draws only while no text style is linked (the file's TEXT styles are the ones that resolve). Each
        // entry that states one is remembered for the copy; whenever an entry changes the link, it is decided again against the link
        // the copy is left with, so an outer entry that detaches takes the underline an inner entry stated.
        if let Some(d) = set.get("style").and_then(|st| fstr(st, "_layerDecoration")) {
            self.copy_layer_decoration.insert(id, decoration_named(d));
        }
        let touches_link =
            set.get("style").is_some() || fbool(set, "_clearTextStyle") == Some(true) || set.get("styles").is_some_and(|s| s.get("text").is_some());
        let layer_decoration = Some(())
            .filter(|_| touches_link && !n.style_refs.get("text").is_some_and(|sid| self.text_style_ids.contains(sid)))
            .and_then(|_| self.copy_layer_decoration.get(&id).copied());
        if let NodeKind::Text(t) = &mut n.kind {
            if let Some(ar) = fbool(set, "autoRename") {
                t.auto_rename = ar;
            }
            if let Some(si) = fbool(set, "textDecorationSkipInk") {
                t.decoration_skip_ink = si;
            }
            if let Some(st) = set.get("style") {
                apply_type_style(&mut t.style, st);
                crate::textfmt::apply_paragraph(t, st);
                if let Some(a) = fstr(st, "textAutoResize") {
                    t.auto_resize = auto_resize(a);
                }
                if fstr(st, "textTruncation") == Some("ENDING") {
                    t.auto_resize = TextAutoResize::Truncate;
                }
                if let Some(m) = st.get("maxLines").and_then(Value::as_u64) {
                    t.max_lines = Some(m.min(u32::MAX as u64) as u32).filter(|m| *m > 0);
                }
                if let Some(ar) = fbool(st, "autoRename") {
                    t.auto_rename = ar;
                }
                if let Some(si) = fbool(st, "textDecorationSkipInk") {
                    t.decoration_skip_ink = si;
                }
            }
            if let Some(d) = layer_decoration {
                t.style.decoration = d;
            }
            if let Some(c) = fstr(set, "characters") {
                if c != t.content {
                    t.runs.clear(); // byte ranges no longer apply
                    self.copy_run_sids.insert(id, Vec::new());
                }
                t.content = c.to_string();
                t.lists.clear();
            }
            if set.get("lineTypes").is_some() {
                crate::textfmt::apply_lines(t, set);
            }
            if set.get("characterStyleOverrides").is_some() {
                let ids: Vec<u64> = farr(set, "characterStyleOverrides").iter().map(|x| x.as_u64().unwrap_or(0)).collect();
                let (runs, sids) = build_runs_with_sids(&t.content, &t.style, &ids, set.get("styleOverrideTable"));
                t.runs = runs;
                self.copy_run_sids.insert(id, sids);
            }
        }
        let col_tracks: Vec<&str> = farr(set, "_gridColumnTrackIds").iter().filter_map(Value::as_str).collect();
        let row_tracks: Vec<&str> = farr(set, "_gridRowTrackIds").iter().filter_map(Value::as_str).collect();
        if !col_tracks.is_empty() || !row_tracks.is_empty() {
            let children = self.doc.get(id).map(|n| n.children.clone()).unwrap_or_default();
            for child_id in children {
                let new_col = if !col_tracks.is_empty() {
                    self.col_anchor_guids.get(&child_id).and_then(|g| col_tracks.iter().position(|t| *t == g.as_str())).map(|idx| idx as u16)
                } else {
                    None
                };
                let new_row = if !row_tracks.is_empty() {
                    self.row_anchor_guids.get(&child_id).and_then(|g| row_tracks.iter().position(|t| *t == g.as_str())).map(|idx| idx as u16)
                } else {
                    None
                };
                if new_col.is_some() || new_row.is_some() {
                    if let Some(child) = self.doc.get_mut(child_id) {
                        if let Some(c) = new_col {
                            child.layout_child.grid_column = Some(c);
                        }
                        if let Some(r) = new_row {
                            child.layout_child.grid_row = Some(r);
                        }
                    }
                }
            }
        }
        if set.get("componentProperties").is_some() || set.get("componentPropertyReferences").is_some() || set.get("variantPropSpecs").is_some() {
            if let Some(mut node_copy) = self.doc.get(id).cloned() {
                self.parse_component_props(&mut node_copy, set);
                if let Some(n) = self.doc.get_mut(id) {
                    n.component = node_copy.component;
                }
                self.resolve_swaps();
                self.apply_props(id, targets, done)?;
                swapped = true;
            }
        }
        Ok(swapped)
    }
}

#[derive(Clone)]
struct RemovedDeferredPage {
    insts: Vec<NodeId>,
    nodes: Vec<NodeId>,
    targets: BTreeMap<NodeId, NodeId>,
    done: BTreeSet<NodeId>,
    overrides: BTreeMap<NodeId, Overrides>,
    override_keys: HashMap<NodeId, std::sync::Arc<str>>,
    col_anchor_guids: HashMap<NodeId, String>,
    row_anchor_guids: HashMap<NodeId, String>,
    grid_col_track_ids: HashMap<NodeId, Vec<String>>,
    grid_row_track_ids: HashMap<NodeId, Vec<String>>,
    no_auto_layout: HashSet<NodeId>,
    scales: BTreeMap<NodeId, f32>,
    unexpanded_instances: BTreeSet<NodeId>,
    instance_roots: HashMap<NodeId, Vec<NodeId>>,
    swap_mains_of: HashMap<NodeId, Vec<NodeId>>,
    self_digests: HashMap<NodeId, BTreeMap<OverrideField, u64>>,
}

struct RemovedDeferredPageGuard {
    data: RemovedDeferredPage,
    inst_count: usize,
    live_stash_count: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    live_stash_records: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    hydrator: std::sync::Weak<std::sync::Mutex<DeferredFigHydrator>>,
}

impl Drop for RemovedDeferredPageGuard {
    fn drop(&mut self) {
        self.live_stash_records.fetch_sub(self.inst_count, std::sync::atomic::Ordering::AcqRel);
        if self.live_stash_count.fetch_sub(1, std::sync::atomic::Ordering::AcqRel) == 1 {
            if let Some(h) = self.hydrator.upgrade() {
                if let Ok(mut guard) = h.lock() {
                    guard.release_shared_if_idle();
                }
            }
        }
    }
}

/// Withdraws the record requests [`Ctx::mark_stored_layout_candidate`] made, on every instance (`only` = `None`) or on
/// the instances in `only`: the geometry they hold is not the one the file stored for the document as it is now.
fn withdraw_stored_layout_requests(doc: &mut Document, only: Option<&HashSet<NodeId>>) {
    let requested: Vec<NodeId> = doc
        .nodes
        .values()
        .filter(|n| n.component.imported_layout.is_some_and(|r| r.is_requested()) && only.is_none_or(|o| o.contains(&n.id)))
        .map(|n| n.id)
        .collect();
    for id in requested {
        if let Some(n) = doc.get_mut(id) {
            n.component.imported_layout = None;
        }
    }
}

struct DeferredFigHydrator {
    pending_by_page: HashMap<NodeId, Vec<NodeId>>,
    hydrated_pages: HashSet<NodeId>,
    targets: BTreeMap<NodeId, NodeId>,
    done: BTreeSet<NodeId>,
    ids: BTreeMap<String, NodeId>,
    overrides: BTreeMap<NodeId, Overrides>,
    override_keys: HashMap<NodeId, std::sync::Arc<str>>,
    col_anchor_guids: HashMap<NodeId, String>,
    row_anchor_guids: HashMap<NodeId, String>,
    grid_col_track_ids: HashMap<NodeId, Vec<String>>,
    grid_row_track_ids: HashMap<NodeId, Vec<String>>,
    no_auto_layout: HashSet<NodeId>,
    copy_run_sids: HashMap<NodeId, Vec<u32>>,
    /// The layer-level `textDecoration` the last override entry gave each text copy, as Figma stores it: it draws only while the copy
    /// has no text style link, so it is decided again whenever an entry changes the link (an outer entry can detach what an inner
    /// entry decorated).
    copy_layer_decoration: HashMap<NodeId, TextDecoration>,
    scales: BTreeMap<NodeId, f32>,
    path_cache: HashMap<String, Path>,
    blob_cache: HashMap<(usize, bool), Path>,
    expanded_comps: HashSet<NodeId>,
    /// The ids of the text styles the file holds (see `Ctx::text_style_ids`).
    text_style_ids: std::sync::Arc<HashSet<String>>,
    next_clone: u64,
    clone_budget_total: usize,
    cloned_nodes: usize,
    budget_exhausted: bool,
    unexpanded_instances: BTreeSet<NodeId>,
    last_error: Option<String>,
    /// Instance -> the mains its derived data was computed against (before the mains they name in turn), for the
    /// instances that still have derived data here (see [`crate::component_fingerprint`]).
    instance_roots: HashMap<NodeId, Vec<NodeId>>,
    /// What those mains held when the file was opened, moved forward over this loader's own writes into them.
    main_trust: crate::component_fingerprint::MainTrust,
    /// Blob index -> the bytes of the outline, for the outlines the derived data of the held instances names.
    derived_outlines: HashMap<usize, std::sync::Arc<[u8]>>,
    /// Instance -> the mains its file record swaps nested instances to (part of its fingerprint).
    swap_mains_of: HashMap<NodeId, Vec<NodeId>>,
    /// Instance -> digest of each field it overrides on itself, as the file was opened.
    self_digests: HashMap<NodeId, BTreeMap<OverrideField, u64>>,
    /// Hash of the variables and styles as the file was opened: a page opened later records its instances' stored
    /// geometry only while they are unchanged (see [`designos_doc::layout_inputs_outside_layers_hash`]).
    layout_inputs_at_open: u64,
    /// `dst_page -> (src_page, old_id -> new_id)` staged by `duplicate_subtree` / `clone_subtree` before `InsertPage` lands.
    staged_copies: HashMap<NodeId, (NodeId, BTreeMap<NodeId, NodeId>)>,
    /// `page -> nodes` whose per-node hydrator metadata was copied for `page`, so `remove_page` can stash them.
    page_nodes: HashMap<NodeId, Vec<NodeId>>,
    /// Weak handle to this hydrator so a dropped [`RemovedDeferredPageGuard`] can release shared maps if idle.
    self_weak: std::sync::Weak<std::sync::Mutex<DeferredFigHydrator>>,
    /// Number of live [`RemovedDeferredPageGuard`] handles held by undo/redo commands.
    live_stash_count: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Total number of pending instance records currently held inside live [`RemovedDeferredPageGuard`] handles.
    live_stash_records: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Count of override records dropped during page duplication because their layer was missing in the copy.
    dropped_duplicate_records: usize,
    _layout_snapshots: crate::instance_self_digest::LayoutSnapshotLease,
}

impl DeferredFigHydrator {
    fn release_shared_if_idle(&mut self) {
        if self.pending_by_page.is_empty() && self.unexpanded_instances.is_empty() && self.live_stash_count.load(std::sync::atomic::Ordering::Acquire) == 0 {
            self.targets.clear();
            self.done.clear();
            self.ids.clear();
            self.overrides.clear();
            self.override_keys.clear();
            self.col_anchor_guids.clear();
            self.row_anchor_guids.clear();
            self.grid_col_track_ids.clear();
            self.grid_row_track_ids.clear();
            self.no_auto_layout.clear();
            self.copy_run_sids.clear();
            self.copy_layer_decoration.clear();
            self.scales.clear();
            self.path_cache.clear();
            self.blob_cache.clear();
            self.expanded_comps.clear();
        }
    }
}

impl std::fmt::Debug for DeferredFigHydrator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeferredFigHydrator").field("pending_pages", &self.pending_by_page.len()).field("hydrated_pages", &self.hydrated_pages.len()).finish()
    }
}

impl designos_doc::PageHydrator for DeferredFigHydrator {
    fn hydrate_page(&mut self, doc: &mut Document, page: NodeId) -> bool {
        if !self.hydrated_pages.insert(page) {
            return false;
        }
        self.page_nodes.remove(&page);
        let Some(insts) = self.pending_by_page.remove(&page) else {
            return false;
        };
        if insts.is_empty() {
            return false;
        }
        // `derivedSymbolData` is a cache from the file, valid only for the main
        // components fingerprinted when the file was imported. A main can be
        // edited while its instance page is still deferred; applying that old
        // cache during hydration would restore stale sizes/transforms over the
        // freshly cloned main. The exporter already performs this check for
        // unopened pages; mirror it before applying the record on open.
        let mut fingerprints = crate::component_fingerprint::Fingerprints::default();
        let mut cleared_derived = HashMap::new();
        for &inst in &insts {
            let Some(&main) = self.targets.get(&inst) else { continue };
            let Some(stored) = self.instance_roots.get(&inst) else { continue };
            let swaps = self.swap_mains_of.get(&inst).map(Vec::as_slice).unwrap_or(&[]);
            let mains = crate::component_fingerprint::instance_mains(doc, inst, main, swaps);
            if !self.main_trust.holds(&mut fingerprints, doc, stored, &mains) {
                if let Some(ov) = self.overrides.get_mut(&inst) {
                    // the data Figma stored for the instance's texts goes with the rest of the derived data: it describes the
                    // main as it was
                    let taken = (std::mem::take(&mut ov.fast_derived), std::mem::take(&mut ov.texts));
                    if !taken.0.is_empty() || !taken.1.is_empty() {
                        cleared_derived.insert(inst, taken);
                    }
                }
            }
        }
        drop(fingerprints);
        let derived_refused: HashSet<NodeId> = cleared_derived.keys().copied().collect();
        let next_clone = self.next_clone.max(doc.peek_next_id().0);
        let saved_insts: Vec<(NodeId, Node)> = insts.iter().filter_map(|&id| doc.get(id).cloned().map(|n| (id, n))).collect();
        let saved_done = self.done.clone();
        let taken_doc = std::mem::take(doc);
        let has_instance_swap_values = taken_doc.nodes.values().any(|n| n.component.values.values().any(|v| matches!(v, PropValue::Instance(t) if t.0 != 0)));
        let mut cx = Ctx {
            doc: taken_doc,
            ids: std::mem::take(&mut self.ids),
            instances: Vec::new(),
            unresolved: Vec::new(),
            overrides: std::mem::take(&mut self.overrides),
            rest_overrides: Vec::new(),
            // Node-level lock overrides were recorded during the initial
            // `link_sources` pass, before deferred hydration starts. Hydrated
            // pages only clone already-linked nodes, so there is no pending
            // presence map to carry here.
            node_lock_fields: HashSet::new(),
            override_keys: std::mem::take(&mut self.override_keys),
            col_anchor_guids: std::mem::take(&mut self.col_anchor_guids),
            row_anchor_guids: std::mem::take(&mut self.row_anchor_guids),
            grid_col_track_ids: std::mem::take(&mut self.grid_col_track_ids),
            grid_row_track_ids: std::mem::take(&mut self.grid_row_track_ids),
            no_auto_layout: std::mem::take(&mut self.no_auto_layout),
            text_run_sids: HashMap::new(),
            copy_run_sids: std::mem::take(&mut self.copy_run_sids),
            copy_layer_decoration: std::mem::take(&mut self.copy_layer_decoration),
            text_wires: HashMap::new(),
            nested_texts: HashMap::new(),
            scales: std::mem::take(&mut self.scales),
            pending_swaps: Vec::new(),
            component_keys: BTreeMap::new(),
            library_keys: BTreeMap::new(),
            proto: Vec::new(),
            overlay_props: BTreeMap::new(),
            flow_pages: Vec::new(),
            path_cache: std::mem::take(&mut self.path_cache),
            blob_cache: std::mem::take(&mut self.blob_cache),
            blobs: &[],
            fast_derived_map: None,
            large_file: true,
            expanded_comps: std::mem::take(&mut self.expanded_comps),
            next_clone,
            clone_budget_total: self.clone_budget_total,
            cloned_nodes: self.cloned_nodes,
            budget_exhausted: self.budget_exhausted,
            unexpanded_instances: BTreeSet::new(),
            has_instance_swap_values,
            has_connectors: false,
            keep_unknown_keys: KEEP_UNKNOWN_KEYS_FROM_BINARY,
            connectors: Vec::new(),
            deferred_pending: None,
            loader_writes: Some(crate::component_fingerprint::LoaderWrites::new(&self.main_trust)),
            text_style_ids: self.text_style_ids.clone(),
        };
        let mut hydration_err: Option<FigError> = None;
        // An instance that sits inside a main component of this page changes that main when it is filled.
        if let Some(writes) = cx.loader_writes.as_mut() {
            for &inst in &insts {
                writes.about_to_write_inside(&cx.doc, inst);
            }
        }
        for &inst in &insts {
            if let Some(opened) = self.self_digests.get(&inst) {
                let layout_edited = cx.doc.get(inst).is_some_and(|n| crate::instance_self_digest::edited_fields(n, opened).contains(&OverrideField::Layout));
                if !layout_edited {
                    if let (Some(snap), Some(n)) = (crate::instance_self_digest::unopened_layout_snapshot(opened), cx.doc.get_mut(inst)) {
                        if let Some(fp) = n.kind.frame_props_mut() {
                            *fp = snap.outer_fp;
                        }
                        n.component.layout_cleared = snap.outer_cleared;
                    }
                }
            }
            let res = if self.targets.contains_key(&inst) {
                cx.expand_rec(inst, &self.targets, &mut self.done)
            } else if !self.done.contains(&inst) {
                cx.apply_overrides(inst, &self.targets, &mut self.done)
            } else {
                Ok(())
            };
            if let Err(e) = res {
                hydration_err = Some(e);
                break;
            }
        }
        if let Some(err) = hydration_err {
            for (inst, (derived, texts)) in cleared_derived {
                if let Some(ov) = cx.overrides.get_mut(&inst) {
                    ov.fast_derived = derived;
                    ov.texts = texts;
                }
            }
            cx.doc.nodes.retain(|&id, _| id.0 < next_clone);
            for (id, node) in saved_insts {
                cx.doc.nodes.insert(id, node);
            }
            self.done = saved_done;
            self.last_error = Some(err.to_string());
            *doc = cx.doc;
            self.ids = cx.ids;
            self.overrides = cx.overrides;
            self.override_keys = cx.override_keys;
            self.col_anchor_guids = cx.col_anchor_guids;
            self.row_anchor_guids = cx.row_anchor_guids;
            self.grid_col_track_ids = cx.grid_col_track_ids;
            self.grid_row_track_ids = cx.grid_row_track_ids;
            self.no_auto_layout = cx.no_auto_layout;
            self.copy_run_sids = cx.copy_run_sids;
            self.copy_layer_decoration = cx.copy_layer_decoration;
            self.scales = cx.scales;
            self.path_cache = cx.path_cache;
            self.blob_cache = cx.blob_cache;
            self.expanded_comps = cx.expanded_comps;
            return false;
        }
        for &inst in &cx.unexpanded_instances {
            if let Some((derived, texts)) = cleared_derived.remove(&inst) {
                if let Some(ov) = cx.overrides.get_mut(&inst) {
                    ov.fast_derived = derived;
                    ov.texts = texts;
                }
            }
            if cx.doc.get(inst).is_some_and(|n| n.children.is_empty()) {
                if let Some((_, saved)) = saved_insts.iter().find(|&&(id, _)| id == inst) {
                    cx.doc.nodes.insert(inst, saved.clone());
                }
            }
        }
        // The flags captured from an unopened `.fig` own entry are only a
        // guard for the pre-hydration sync pass. Once the instance has its
        // subtree and overrides materialized, its persistent override set is
        // authoritative again; keeping the transient set would leak stale
        // runtime state into later copies and reset operations.
        for &inst in &insts {
            if !cx.unexpanded_instances.contains(&inst) {
                if let Some(node) = cx.doc.get_mut(inst) {
                    node.component.clear_fig_own_entry_flags();
                }
            }
        }
        cx.mark_custom_instance_slots();
        // The document records the stored geometry of this page's instances once the loader is released (a record
        // needs a sync, which reads the loader). Not where the main changed since the file was opened, nor anywhere
        // once variables or styles changed: the stored geometry was laid out for the values the file had.
        if designos_doc::layout_inputs_outside_layers_hash(&cx.doc) == self.layout_inputs_at_open {
            withdraw_stored_layout_requests(&mut cx.doc, Some(&derived_refused));
        } else {
            withdraw_stored_layout_requests(&mut cx.doc, None);
        }
        if cx.next_clone > 1 {
            cx.doc.reserve_ids(NodeId(cx.next_clone - 1));
        }
        if let Some(writes) = cx.loader_writes.take() {
            self.main_trust.advance(&cx.doc, &writes);
        }
        self.next_clone = cx.next_clone;
        self.cloned_nodes = cx.cloned_nodes;
        self.budget_exhausted = cx.budget_exhausted;
        self.unexpanded_instances.extend(cx.unexpanded_instances);
        *doc = cx.doc;
        self.ids = cx.ids;
        self.overrides = cx.overrides;
        self.override_keys = cx.override_keys;
        self.col_anchor_guids = cx.col_anchor_guids;
        self.row_anchor_guids = cx.row_anchor_guids;
        self.grid_col_track_ids = cx.grid_col_track_ids;
        self.grid_row_track_ids = cx.grid_row_track_ids;
        self.no_auto_layout = cx.no_auto_layout;
        self.copy_run_sids = cx.copy_run_sids;
        self.copy_layer_decoration = cx.copy_layer_decoration;
        self.scales = cx.scales;
        self.path_cache = cx.path_cache;
        self.blob_cache = cx.blob_cache;
        self.expanded_comps = cx.expanded_comps;
        self.release_shared_if_idle();
        true
    }

    fn hydrate_all(&mut self, doc: &mut Document) -> bool {
        let mut pages: Vec<NodeId> = self.pending_by_page.keys().copied().collect();
        pages.sort();
        let mut any = false;
        for page in pages {
            if self.hydrate_page(doc, page) {
                any = true;
            }
        }
        any
    }

    fn is_hydrated(&self, page: NodeId) -> bool {
        self.hydrated_pages.contains(&page) || !self.pending_by_page.contains_key(&page)
    }

    fn expand_component_scratch(&mut self, doc: &Document, component: NodeId) -> Option<Document> {
        if self.expanded_comps.contains(&component) || self.pending_by_page.is_empty() {
            return None;
        }
        let mut has_direct_pending = false;
        doc.walk(component, |n, _| {
            if n.id != component && self.targets.contains_key(&n.id) && !self.done.contains(&n.id) {
                has_direct_pending = true;
            }
        });
        if !has_direct_pending {
            return None;
        }
        let mut comp_queue = vec![component];
        let mut visited_comps = HashSet::new();
        let mut all_insts = BTreeSet::new();
        let mut pending_insts = BTreeSet::new();
        let mut has_instance_swap_values = false;
        while let Some(c) = comp_queue.pop() {
            if !visited_comps.insert(c) {
                continue;
            }
            if c != component {
                if let Some(parent_id) = doc.get(c).and_then(|n| n.parent) {
                    if let Some(parent) = doc.get(parent_id) {
                        if matches!(parent.kind, NodeKind::ComponentSet(_)) {
                            for &sibling in &parent.children {
                                if doc.get(sibling).is_some_and(|s| matches!(s.kind, NodeKind::Component(_))) && !visited_comps.contains(&sibling) {
                                    comp_queue.push(sibling);
                                }
                            }
                        }
                    }
                }
            }
            doc.walk(c, |n, _| {
                if n.component.values.values().any(|v| matches!(v, PropValue::Instance(t) if t.0 != 0)) {
                    has_instance_swap_values = true;
                }
                if n.id != c {
                    if let Some(&target) = self.targets.get(&n.id) {
                        all_insts.insert(n.id);
                        if !self.done.contains(&n.id) {
                            pending_insts.insert(n.id);
                            if !visited_comps.contains(&target) {
                                comp_queue.push(target);
                            }
                            if let Some(swaps) = self.swap_mains_of.get(&n.id) {
                                for &s in swaps {
                                    if !visited_comps.contains(&s) {
                                        comp_queue.push(s);
                                    }
                                }
                            }
                        }
                    }
                }
                for v in n.component.values.values() {
                    if let PropValue::Instance(t) = v {
                        if t.0 != 0 && !visited_comps.contains(t) {
                            comp_queue.push(*t);
                        }
                    }
                }
            });
        }
        if pending_insts.is_empty() {
            return None;
        }

        let mut scratch_doc = Document::new(&doc.name);
        for &c in &visited_comps {
            if let Some(parent_id) = doc.get(c).and_then(|n| n.parent) {
                if let Some(parent) = doc.get(parent_id) {
                    if matches!(parent.kind, NodeKind::ComponentSet(_)) && !scratch_doc.nodes.contains_key(&parent_id) {
                        scratch_doc.nodes.insert(parent_id, parent.clone());
                    }
                }
            }
            doc.walk(c, |n, _| {
                scratch_doc.nodes.insert(n.id, n.clone());
            });
        }

        let mut scratch_targets = BTreeMap::new();
        let mut scratch_done = BTreeSet::new();
        for &inst in &all_insts {
            if let Some(&target) = self.targets.get(&inst) {
                scratch_targets.insert(inst, target);
            }
            if self.done.contains(&inst) {
                scratch_done.insert(inst);
            }
        }

        let mut fingerprints = crate::component_fingerprint::Fingerprints::default();
        let mut scratch_overrides = BTreeMap::new();
        for &inst in &pending_insts {
            let Some(mut ov) = self.overrides.get(&inst).cloned() else { continue };
            if let (Some(&main), Some(stored)) = (self.targets.get(&inst), self.instance_roots.get(&inst)) {
                let swaps = self.swap_mains_of.get(&inst).map(Vec::as_slice).unwrap_or(&[]);
                let mains = crate::component_fingerprint::instance_mains(doc, inst, main, swaps);
                if !self.main_trust.holds(&mut fingerprints, doc, stored, &mains) {
                    ov.fast_derived.clear();
                    ov.texts.clear();
                }
            }
            scratch_overrides.insert(inst, ov);
        }
        drop(fingerprints);

        let mut scratch_override_keys = HashMap::new();
        let mut scratch_col_anchors = HashMap::new();
        let mut scratch_row_anchors = HashMap::new();
        let mut scratch_col_tracks = HashMap::new();
        let mut scratch_row_tracks = HashMap::new();
        let mut scratch_no_auto_layout = HashSet::new();
        let mut scratch_copy_run_sids = HashMap::new();
        let mut scratch_copy_layer_decoration = HashMap::new();
        let mut scratch_scales = BTreeMap::new();
        for (&id, node) in &scratch_doc.nodes {
            if let Some(v) = self.override_keys.get(&id).cloned() {
                scratch_override_keys.insert(id, v);
            }
            if !has_instance_swap_values {
                has_instance_swap_values = node.component.values.values().any(|v| matches!(v, PropValue::Instance(t) if t.0 != 0));
            }
            if let Some(v) = self.col_anchor_guids.get(&id).cloned() {
                scratch_col_anchors.insert(id, v);
            }
            if let Some(v) = self.row_anchor_guids.get(&id).cloned() {
                scratch_row_anchors.insert(id, v);
            }
            if let Some(v) = self.grid_col_track_ids.get(&id).cloned() {
                scratch_col_tracks.insert(id, v);
            }
            if let Some(v) = self.grid_row_track_ids.get(&id).cloned() {
                scratch_row_tracks.insert(id, v);
            }
            if self.no_auto_layout.contains(&id) {
                scratch_no_auto_layout.insert(id);
            }
            if let Some(v) = self.copy_run_sids.get(&id).cloned() {
                scratch_copy_run_sids.insert(id, v);
            }
            if let Some(&v) = self.copy_layer_decoration.get(&id) {
                scratch_copy_layer_decoration.insert(id, v);
            }
            if let Some(&v) = self.scales.get(&id) {
                scratch_scales.insert(id, v);
            }
        }

        let next_clone = self.next_clone.max(doc.peek_next_id().0);
        let mut cx = Ctx {
            doc: scratch_doc,
            ids: std::mem::take(&mut self.ids),
            instances: Vec::new(),
            unresolved: Vec::new(),
            overrides: scratch_overrides,
            rest_overrides: Vec::new(),
            node_lock_fields: HashSet::new(),
            override_keys: scratch_override_keys,
            col_anchor_guids: scratch_col_anchors,
            row_anchor_guids: scratch_row_anchors,
            grid_col_track_ids: scratch_col_tracks,
            grid_row_track_ids: scratch_row_tracks,
            no_auto_layout: scratch_no_auto_layout,
            text_run_sids: HashMap::new(),
            copy_run_sids: scratch_copy_run_sids,
            copy_layer_decoration: scratch_copy_layer_decoration,
            text_wires: HashMap::new(),
            nested_texts: HashMap::new(),
            scales: scratch_scales,
            pending_swaps: Vec::new(),
            component_keys: BTreeMap::new(),
            library_keys: BTreeMap::new(),
            proto: Vec::new(),
            overlay_props: BTreeMap::new(),
            flow_pages: Vec::new(),
            path_cache: std::mem::take(&mut self.path_cache),
            blob_cache: std::mem::take(&mut self.blob_cache),
            blobs: &[],
            fast_derived_map: None,
            large_file: true,
            expanded_comps: self.expanded_comps.clone(),
            text_style_ids: self.text_style_ids.clone(),
            next_clone,
            clone_budget_total: self.clone_budget_total,
            cloned_nodes: self.cloned_nodes,
            budget_exhausted: self.budget_exhausted,
            unexpanded_instances: BTreeSet::new(),
            has_instance_swap_values,
            has_connectors: false,
            keep_unknown_keys: KEEP_UNKNOWN_KEYS_FROM_BINARY,
            connectors: Vec::new(),
            deferred_pending: None,
            loader_writes: None,
        };
        let res = cx.expand_nested(component, &scratch_targets, &mut scratch_done);
        if res.is_ok() && !cx.budget_exhausted && cx.unexpanded_instances.is_empty() {
            cx.mark_custom_instance_slots();
        }
        self.ids = cx.ids;
        self.path_cache = cx.path_cache;
        self.blob_cache = cx.blob_cache;
        if let Err(err) = res {
            self.unexpanded_instances.extend(pending_insts);
            eprintln!("designos-fig: scratch component expansion of {component:?} failed: {err}");
            return None;
        }
        if cx.budget_exhausted || !cx.unexpanded_instances.is_empty() {
            self.unexpanded_instances.extend(pending_insts);
            eprintln!(
                "designos-fig: clone budget ({}) reached while expanding component {component:?}; {} nested instance(s) left unexpanded",
                self.clone_budget_total,
                self.unexpanded_instances.len()
            );
            return None;
        }
        Some(cx.doc)
    }

    fn is_pending_instance(&self, instance: NodeId) -> bool {
        self.targets.contains_key(&instance) && !self.done.contains(&instance)
    }

    fn unexpanded_instances(&self) -> usize {
        self.unexpanded_instances.len()
    }

    fn take_unexpanded_instances(&mut self) -> usize {
        let n = self.unexpanded_instances.len();
        self.unexpanded_instances.clear();
        n
    }

    fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    fn take_last_error(&mut self) -> Option<String> {
        self.last_error.take()
    }

    fn pending_instance_overrides(&self, instance: NodeId) -> Option<String> {
        self.overrides.get(&instance)?.kept.as_deref().map(String::from)
    }

    fn pending_instance_derived(&self, instance: NodeId) -> Option<designos_doc::PendingDerived> {
        let derived = &self.overrides.get(&instance)?.fast_derived;
        let fingerprint = self.main_trust.fingerprint(self.instance_roots.get(&instance)?);
        let swap_mains = self.swap_mains_of.get(&instance).cloned().unwrap_or_default();
        let outlines = |list: &Option<Vec<(usize, bool)>>| -> Vec<designos_doc::PendingOutline> {
            list.iter()
                .flatten()
                .filter_map(|&(idx, even_odd)| Some(designos_doc::PendingOutline { id: idx as u64, even_odd, bytes: self.derived_outlines.get(&idx)?.clone() }))
                .collect()
        };
        let entries: Vec<designos_doc::PendingDerivedEntry> = derived
            .iter()
            .map(|d| designos_doc::PendingDerivedEntry {
                path: d.path.clone(),
                size: d.size.map(|s| [s.x, s.y]),
                transform: d.transform.map(|t| [t.a, t.b, t.c, t.d, t.tx, t.ty]),
                fill: outlines(&d.fill_geometry),
                stroke: outlines(&d.stroke_geometry),
            })
            .filter(|e| e.size.is_some() || e.transform.is_some() || !e.fill.is_empty() || !e.stroke.is_empty())
            .collect();
        (!entries.is_empty()).then_some(designos_doc::PendingDerived { fingerprint, entries, swap_mains })
    }

    fn pending_instance_self_digests(&self, instance: NodeId) -> Option<BTreeMap<OverrideField, u64>> {
        self.self_digests.get(&instance).cloned()
    }

    fn stage_duplicated_page(&mut self, src_page: NodeId, dst_page: NodeId, id_map: BTreeMap<NodeId, NodeId>) {
        if !self.hydrated_pages.contains(&src_page) && self.pending_by_page.contains_key(&src_page) {
            self.staged_copies.insert(dst_page, (src_page, id_map));
        }
    }

    fn insert_page(&mut self, doc: &Document, page: NodeId, stash: Option<designos_doc::DeferredPageStash>) {
        if let Some(stash) = stash {
            if let Some(guard) = stash.0.downcast_ref::<RemovedDeferredPageGuard>() {
                let removed = guard.data.clone();
                self.targets.extend(removed.targets);
                self.done.extend(removed.done);
                self.overrides.extend(removed.overrides);
                self.override_keys.extend(removed.override_keys);
                self.col_anchor_guids.extend(removed.col_anchor_guids);
                self.row_anchor_guids.extend(removed.row_anchor_guids);
                self.grid_col_track_ids.extend(removed.grid_col_track_ids);
                self.grid_row_track_ids.extend(removed.grid_row_track_ids);
                self.no_auto_layout.extend(removed.no_auto_layout);
                self.scales.extend(removed.scales);
                self.unexpanded_instances.extend(removed.unexpanded_instances);
                self.instance_roots.extend(removed.instance_roots);
                self.swap_mains_of.extend(removed.swap_mains_of);
                self.self_digests.extend(removed.self_digests);
                self.pending_by_page.insert(page, removed.insts);
                if !removed.nodes.is_empty() {
                    self.page_nodes.insert(page, removed.nodes);
                }
                self.hydrated_pages.remove(&page);
            }
            return;
        }
        let Some((src_page, id_map)) = self.staged_copies.remove(&page) else {
            if !self.hydrated_pages.contains(&page) && !self.pending_by_page.contains_key(&page) {
                let mut unstaged_insts = 0usize;
                doc.walk(page, |n, _| {
                    if matches!(n.kind, NodeKind::Instance { .. })
                        && n.children.is_empty()
                        && !self.targets.contains_key(&n.id)
                        && !self.overrides.contains_key(&n.id)
                    {
                        unstaged_insts += 1;
                    }
                });
                if unstaged_insts > 0 {
                    self.dropped_duplicate_records += unstaged_insts;
                    eprintln!(
                        "designos-fig: inserted page {page:?} was not staged as a duplicate; dropped {unstaged_insts} unhydrated instance override record(s)"
                    );
                }
            }
            return;
        };
        if self.hydrated_pages.contains(&src_page) {
            return;
        }
        let Some(src_insts) = self.pending_by_page.get(&src_page).cloned() else {
            return;
        };
        let mut dst_insts = Vec::with_capacity(src_insts.len());
        let mut dropped = 0usize;
        for old_inst in src_insts {
            let Some(new_inst) = id_map.get(&old_inst).copied().filter(|&id| doc.get(id).is_some() && doc.is_ancestor(page, id)) else {
                dropped += 1;
                continue;
            };
            dst_insts.push(new_inst);
            if let Some(&target) = self.targets.get(&old_inst) {
                self.targets.insert(new_inst, target);
            }
            if self.done.contains(&old_inst) {
                self.done.insert(new_inst);
            }
            if let Some(ov) = self.overrides.get(&old_inst).cloned() {
                self.overrides.insert(new_inst, ov);
            }
            if let Some(&scale) = self.scales.get(&old_inst) {
                self.scales.insert(new_inst, scale);
            }
            if self.unexpanded_instances.contains(&old_inst) {
                self.unexpanded_instances.insert(new_inst);
            }
            if let Some(roots) = self.instance_roots.get(&old_inst).cloned() {
                self.instance_roots.insert(new_inst, roots);
            }
            if let Some(swaps) = self.swap_mains_of.get(&old_inst).cloned() {
                self.swap_mains_of.insert(new_inst, swaps);
            }
            if let Some(digests) = self.self_digests.get(&old_inst).cloned() {
                self.self_digests.insert(new_inst, digests);
            }
        }
        let mut dst_nodes = Vec::new();
        for (&old_id, &new_id) in &id_map {
            if doc.get(new_id).is_none() || !doc.is_ancestor(page, new_id) {
                continue;
            }
            let mut has_meta = false;
            if let Some(v) = self.override_keys.get(&old_id).cloned() {
                self.override_keys.insert(new_id, v);
                has_meta = true;
            }
            if let Some(v) = self.col_anchor_guids.get(&old_id).cloned() {
                self.col_anchor_guids.insert(new_id, v);
                has_meta = true;
            }
            if let Some(v) = self.row_anchor_guids.get(&old_id).cloned() {
                self.row_anchor_guids.insert(new_id, v);
                has_meta = true;
            }
            if let Some(v) = self.grid_col_track_ids.get(&old_id).cloned() {
                self.grid_col_track_ids.insert(new_id, v);
                has_meta = true;
            }
            if let Some(v) = self.grid_row_track_ids.get(&old_id).cloned() {
                self.grid_row_track_ids.insert(new_id, v);
                has_meta = true;
            }
            if self.no_auto_layout.contains(&old_id) {
                self.no_auto_layout.insert(new_id);
                has_meta = true;
            }
            if has_meta {
                dst_nodes.push(new_id);
            }
        }
        if dropped > 0 {
            self.dropped_duplicate_records += dropped;
            eprintln!(
                "designos-fig: duplicating deferred page {src_page:?} -> {page:?} dropped {dropped} override record(s) whose layer is missing in the copy"
            );
        }
        if !dst_insts.is_empty() {
            self.pending_by_page.insert(page, dst_insts);
            if !dst_nodes.is_empty() {
                self.page_nodes.insert(page, dst_nodes);
            }
            self.hydrated_pages.remove(&page);
        }
    }

    fn remove_page(&mut self, page: NodeId) -> Option<designos_doc::DeferredPageStash> {
        self.staged_copies.remove(&page);
        let insts = self.pending_by_page.remove(&page)?;
        let nodes = self.page_nodes.remove(&page).unwrap_or_default();
        let mut removed = RemovedDeferredPage {
            insts: Vec::with_capacity(insts.len()),
            nodes: Vec::with_capacity(nodes.len()),
            targets: BTreeMap::new(),
            done: BTreeSet::new(),
            overrides: BTreeMap::new(),
            override_keys: HashMap::new(),
            col_anchor_guids: HashMap::new(),
            row_anchor_guids: HashMap::new(),
            grid_col_track_ids: HashMap::new(),
            grid_row_track_ids: HashMap::new(),
            no_auto_layout: HashSet::new(),
            scales: BTreeMap::new(),
            unexpanded_instances: BTreeSet::new(),
            instance_roots: HashMap::new(),
            swap_mains_of: HashMap::new(),
            self_digests: HashMap::new(),
        };
        for inst in insts {
            if let Some(v) = self.targets.remove(&inst) {
                removed.targets.insert(inst, v);
            }
            if self.done.remove(&inst) {
                removed.done.insert(inst);
            }
            if let Some(v) = self.overrides.remove(&inst) {
                removed.overrides.insert(inst, v);
            }
            if let Some(v) = self.scales.remove(&inst) {
                removed.scales.insert(inst, v);
            }
            if self.unexpanded_instances.remove(&inst) {
                removed.unexpanded_instances.insert(inst);
            }
            if let Some(v) = self.instance_roots.remove(&inst) {
                removed.instance_roots.insert(inst, v);
            }
            if let Some(v) = self.swap_mains_of.remove(&inst) {
                removed.swap_mains_of.insert(inst, v);
            }
            if let Some(v) = self.self_digests.remove(&inst) {
                removed.self_digests.insert(inst, v);
            }
            removed.insts.push(inst);
        }
        for node in nodes {
            if let Some(v) = self.override_keys.remove(&node) {
                removed.override_keys.insert(node, v);
            }
            if let Some(v) = self.col_anchor_guids.remove(&node) {
                removed.col_anchor_guids.insert(node, v);
            }
            if let Some(v) = self.row_anchor_guids.remove(&node) {
                removed.row_anchor_guids.insert(node, v);
            }
            if let Some(v) = self.grid_col_track_ids.remove(&node) {
                removed.grid_col_track_ids.insert(node, v);
            }
            if let Some(v) = self.grid_row_track_ids.remove(&node) {
                removed.grid_row_track_ids.insert(node, v);
            }
            if self.no_auto_layout.remove(&node) {
                removed.no_auto_layout.insert(node);
            }
            removed.nodes.push(node);
        }
        let inst_count = removed.insts.len();
        self.live_stash_count.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.live_stash_records.fetch_add(inst_count, std::sync::atomic::Ordering::AcqRel);
        Some(designos_doc::DeferredPageStash(std::sync::Arc::new(RemovedDeferredPageGuard {
            data: removed,
            inst_count,
            live_stash_count: self.live_stash_count.clone(),
            live_stash_records: self.live_stash_records.clone(),
            hydrator: self.self_weak.clone(),
        })))
    }

    fn dropped_duplicate_records(&self) -> usize {
        self.dropped_duplicate_records
    }

    fn take_dropped_duplicate_records(&mut self) -> usize {
        std::mem::take(&mut self.dropped_duplicate_records)
    }

    fn stored_record_count(&self) -> usize {
        self.pending_by_page.values().map(Vec::len).sum::<usize>() + self.live_stash_records.load(std::sync::atomic::Ordering::Acquire)
    }

    fn shared_map_entry_count(&self) -> usize {
        self.ids.len() + self.overrides.len() + self.override_keys.len() + self.path_cache.len() + self.blob_cache.len()
    }
}

/// The hidden library page stands for the file's internal-only canvases. The first one is the canvas a `.fig` save writes the
/// styles, variables and library components under, so its guid is kept as the page's source id: a save then writes the records
/// below it under the parent the file gave them. A later canvas (a file can hold several) leaves the page as it is.
fn note_internal_canvas_guid(doc: &mut Document, lib: NodeId, canvas_id: Option<&str>) {
    let Some(id) = canvas_id.filter(|id| !id.is_empty()) else { return };
    if let Some(page) = doc.get_mut(lib).filter(|page| page.source_id.is_none()) {
        page.source_id = Some(id.to_string());
    }
}

/// Style values that the file states on the style node (`.fig` imports put them in the `styles`
/// map): the node's values replace the copy seeded from the first consumer, and a style no node
/// uses is kept too. REST JSON carries no values there, so it is left as seeded.
fn apply_style_node_values(doc: &mut Document, styles: Option<&Value>) {
    let Some(map) = styles.and_then(Value::as_object) else { return };
    for (id, m) in map {
        let style = match fstr(m, "styleType") {
            Some("FILL" | "STROKE") if m.get("fills").is_some() => Style::Fill(parse_paints(m.get("fills"))),
            Some("FILL" | "STROKE") if !doc.styles.contains_key(id) && m.get("boundVariables").is_some() => Style::Fill(Vec::new()),
            Some("TEXT") if m.get("style").is_some() || m.get("fills").is_some() || (!doc.styles.contains_key(id) && m.get("boundVariables").is_some()) => {
                let mut ts = match doc.styles.get(id) {
                    Some(Style::Text(existing)) => existing.clone(),
                    _ => TextStyle::default(),
                };
                if let Some(st) = m.get("style") {
                    apply_type_style(&mut ts, st);
                }
                if m.get("fills").is_some() {
                    ts.fills = parse_paints(m.get("fills"));
                }
                Style::Text(ts)
            }
            Some("EFFECT") if m.get("effects").is_some() => Style::Effect(farr(m, "effects").iter().filter_map(parse_effect).collect()),
            Some("EFFECT") if !doc.styles.contains_key(id) && m.get("boundVariables").is_some() => Style::Effect(Vec::new()),
            Some("GRID") if m.get("layoutGrids").is_some() => Style::Grid(farr(m, "layoutGrids").iter().filter_map(parse_grid).collect()),
            Some("ANIMATION") => {
                let timelines: Vec<designos_doc::Timeline> = m.get("timelines").cloned().and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
                for n in doc.nodes.values_mut() {
                    if n.style_refs.get("animation").is_some_and(|k| k == id)
                        && n.motion.as_deref().is_none_or(|mo| mo.timelines.is_empty())
                        && !timelines.is_empty()
                    {
                        designos_doc::apply_style_values(n, &Style::Animation(timelines.clone()), id);
                    }
                }
                Style::Animation(timelines)
            }
            _ => continue,
        };
        doc.styles.insert(id.clone(), style);
    }
}

/// Counts the variables that layer and style bindings name but the document does not hold, each variable once
/// however many bindings refer to it. The bindings are not deleted: a variables payload imported later
/// (`import_variables_json`) makes them live.
fn count_missing_variable_bindings(doc: &Document) -> usize {
    let layer_bindings = doc.nodes.values().flat_map(|node| node.variables.bindings.values());
    let style_bindings = doc.style_meta.values().flat_map(|meta| meta.bindings.values());
    let missing: BTreeSet<&str> = layer_bindings.chain(style_bindings).filter(|id| !doc.variables.contains_key(*id)).map(String::as_str).collect();
    missing.len()
}

/// The decoration a REST `textDecoration` value names.
fn decoration_named(name: &str) -> TextDecoration {
    match name {
        "UNDERLINE" => TextDecoration::Underline,
        "STRIKETHROUGH" => TextDecoration::Strikethrough,
        _ => TextDecoration::None,
    }
}

/// The ids of the text styles in the top-level REST `styles` map: the styles a text link can resolve to.
fn text_style_ids_of(styles: Option<&Value>) -> std::sync::Arc<HashSet<String>> {
    let ids = styles.and_then(Value::as_object).map(|m| m.iter().filter(|(_, s)| fstr(s, "styleType") == Some("TEXT")).map(|(id, _)| id.clone()).collect());
    std::sync::Arc::new(ids.unwrap_or_default())
}

/// Library style metadata from the top-level REST `styles` map. A FILL style
/// that is only ever used as a stroke gets [`StyleProperty::Stroke`].
fn style_meta(styles: Option<&Value>, doc: &Document) -> BTreeMap<String, StyleMeta> {
    let mut out = BTreeMap::new();
    let Some(map) = styles.and_then(Value::as_object) else { return out };
    if map.is_empty() {
        return out;
    }
    let mut used_as_fill: BTreeSet<&str> = BTreeSet::new();
    let mut used_as_stroke: BTreeSet<&str> = BTreeSet::new();
    for n in doc.nodes.values() {
        if n.component.source.is_some() {
            continue;
        }
        for (k, sid) in &n.style_refs {
            match k.as_str() {
                "stroke" => used_as_stroke.insert(sid),
                "fill" => used_as_fill.insert(sid),
                _ => continue,
            };
        }
    }
    for (id, m) in map {
        if !doc.styles.contains_key(id)
            || fbool(m, "isSoftDeleted") == Some(true)
            || fbool(m, "isSoftDeletedStyle") == Some(true)
            || fstr(m, "phase") == Some("REMOVED")
        {
            continue;
        }
        let property = match fstr(m, "styleType") {
            Some("TEXT") => StyleProperty::Text,
            Some("EFFECT") => StyleProperty::Effect,
            Some("GRID") => StyleProperty::Grid,
            Some("ANIMATION") => StyleProperty::Animation,
            Some("STROKE") => StyleProperty::Stroke,
            _ if used_as_stroke.contains(id.as_str()) && !used_as_fill.contains(id.as_str()) => StyleProperty::Stroke,
            _ => StyleProperty::Fill,
        };
        let bindings = crate::variables::parse_node_variables(m).bindings;
        out.insert(
            id.clone(),
            StyleMeta {
                name: fstr(m, "name").unwrap_or("").to_string(),
                key: fstr(m, "key").map(String::from).filter(|k| !k.is_empty()),
                description: fstr(m, "description").unwrap_or("").to_string(),
                property,
                bindings,
                ..Default::default()
            },
        );
    }
    out
}

/// Property name without Figma's `#<id>` suffix.
fn prop_name(key: &str) -> String {
    key.split('#').next().unwrap_or(key).to_string()
}

/// For an id inside an instance copy (`I<inst>;<a>;<b>`), the id of the node
/// of the main component it mirrors (`<a>`, or `I<a>;<b>` when nested).
fn counterpart_key(sid: &str) -> Option<String> {
    let rest = sid.strip_prefix('I')?;
    let mut segs = rest.split(';');
    segs.next()?;
    let tail: Vec<&str> = segs.collect();
    match tail.len() {
        0 => None,
        1 => Some(tail[0].to_string()),
        _ => Some(format!("I{}", tail.join(";"))),
    }
}

/// Maps a REST field name (as in `overriddenFields` or an override entry) to
/// the document-model override category.
pub(crate) fn override_field(key: &str, is_text: bool) -> Option<OverrideField> {
    Some(match key {
        "name" => OverrideField::Name,
        "visible" => OverrideField::Visible,
        "locked" => OverrideField::Locked,
        "preserveRatio" | "lockAspect" => OverrideField::LockAspect,
        "opacity" => OverrideField::Opacity,
        "blendMode" => OverrideField::Blend,
        "size" => OverrideField::Size,
        "relativeTransform" | "transform" => OverrideField::Transform,
        "fills" | "_clearFillStyle" if is_text => OverrideField::TextStyle,
        "fills" | "_clearFillStyle" => OverrideField::Fills,
        "strokes"
        | "_clearStrokeStyle"
        | "strokeWeight"
        | "strokeAlign"
        | "strokeCap"
        | "strokeJoin"
        | "strokeDashes"
        | "strokeMiterLimit"
        | "strokeMiterAngle"
        | "individualStrokeWeights" => OverrideField::Stroke,
        "effects" => OverrideField::Effects,
        "cornerRadius" | "rectangleCornerRadii" | "cornerSmoothing" => OverrideField::CornerRadii,
        "arcData" => OverrideField::Arc,
        "characters" => OverrideField::Characters,
        "style"
        | "characterStyleOverrides"
        | "styleOverrideTable"
        | "fontSize"
        | "fontName"
        | "fontFamily"
        | "textAutoResize"
        | "textTruncation"
        | "lineTypes"
        | "lineIndentations"
        | "opentypeFlags"
        | "fontVariations"
        | "textWrapStyle"
        | "maxLines"
        | "_clearTextStyle" => OverrideField::TextStyle,
        // On a text node the `.fig` importer writes `styles` only as `{"text": id}`: the text-style link changed.
        "styles" if is_text => OverrideField::TextStyle,
        "layoutMode"
        | "itemSpacing"
        | "counterAxisSpacing"
        | "paddingLeft"
        | "paddingRight"
        | "paddingTop"
        | "paddingBottom"
        | "primaryAxisAlignItems"
        | "counterAxisAlignItems"
        | "counterAxisAlignContent"
        | "stackLayoutVersion"
        | "primaryAxisSizingMode"
        | "counterAxisSizingMode"
        | "layoutWrap"
        | "strokesIncludedInLayout"
        | "itemReverseZIndex"
        | "clipsContent"
        | "layoutGrids"
        | "layoutAlign"
        | "layoutGrow"
        | "layoutPositioning"
        | "stackChildMarginTop"
        | "stackChildMarginRight"
        | "stackChildMarginBottom"
        | "stackChildMarginLeft"
        | "layoutSizingHorizontal"
        | "layoutSizingVertical"
        | "gridColumns"
        | "gridRows"
        | "gridColumnsSizing"
        | "gridRowsSizing"
        | "gridAutoTracks"
        | "gridColumnSpan"
        | "gridRowSpan"
        | "gridColumnAnchorIndex"
        | "gridRowAnchorIndex"
        | "gridChildHorizontalAlign"
        | "gridChildVerticalAlign" => OverrideField::Layout,
        "componentId" | "mainComponent" | "overrides" => OverrideField::MainComponent,
        "slotContent" => OverrideField::SlotContent,
        _ => return None,
    })
}

fn abs_origin(v: &Value) -> Option<Vec2> {
    let b = v.get("absoluteBoundingBox")?;
    Some(Vec2::new(fnum(b, "x")?, fnum(b, "y")?))
}

fn parse_transform(v: &Value) -> Option<Affine> {
    let r = v.as_array()?;
    let row = |i: usize| -> Option<[f32; 3]> {
        let a = r.get(i)?.as_array()?;
        Some([num(a.first()?)?, num(a.get(1)?)?, num(a.get(2)?)?])
    };
    let (r0, r1) = (row(0)?, row(1)?);
    Some(Affine { a: r0[0], c: r0[1], tx: r0[2], b: r1[0], d: r1[1], ty: r1[2] })
}

fn parse_geometry_cached(items: &[Value], cache: &mut HashMap<String, Path>, blob_cache: &mut HashMap<(usize, bool), Path>, blobs: &[&[u8]]) -> Vec<Path> {
    let mut out = Vec::with_capacity(items.len());
    for g in items {
        let odd = matches!(fstr(g, "windingRule"), Some("EVENODD"));
        let rule = if odd { FillRule::EvenOdd } else { FillRule::NonZero };
        if let Some(idx) = g.get("_blob").and_then(Value::as_u64).map(|x| x as usize) {
            if let Some(p) = blob_cache.get(&(idx, odd)).cloned() {
                out.push(p);
            } else if let Some(blob) = blobs.get(idx) {
                let p = crate::fig::commands_blob_to_path(blob, odd);
                blob_cache.insert((idx, odd), p.clone());
                out.push(p);
            }
            continue;
        }
        let Some(d) = fstr(g, "path") else { continue };
        if let Some(mut p) = cache.get(d).cloned() {
            p.fill_rule = rule;
            out.push(p);
        } else {
            let p = parse_path(d, rule);
            cache.insert(d.to_string(), p.clone());
            out.push(p);
        }
    }
    out
}

/// Parses `.fig` v106 CSS-grid track strings (e.g. `"1fr 2fr 120px auto"`,
/// `"repeat(3, 1fr)"`, `"minmax(0, 1fr)"`) into track count + up to [`MAX_GRID_TRACKS`] [`GridTrack`]s.
fn parse_grid_sizing(s: &str) -> (u32, GridTracks) {
    fn parse_one(tok: &str) -> GridTrack {
        let t = tok.trim();
        let lower = t.to_ascii_lowercase();
        if let Some(inner) = lower.strip_prefix("minmax(").and_then(|r| r.strip_suffix(')')) {
            if let Some((_, max_part)) = inner.rsplit_once(',') {
                return parse_one(max_part);
            }
        }
        let finite = |s: &str| s.trim().parse::<f32>().ok().filter(|v| v.is_finite());
        if matches!(lower.as_str(), "auto" | "min-content" | "max-content" | "fit-content") {
            GridTrack::Hug
        } else if let Some(fr) = lower.strip_suffix("fr") {
            GridTrack::Flex(finite(fr).unwrap_or(1.0).max(0.01))
        } else if let Some(px) = lower.strip_suffix("px") {
            GridTrack::Fixed(finite(px).unwrap_or(0.0).max(0.0))
        } else if let Some(v) = finite(&lower) {
            GridTrack::Fixed(v.max(0.0))
        } else {
            GridTrack::Flex(1.0)
        }
    }

    /// Tracks seen so far: the first [`KEPT_TRACKS`] are kept, the rest are only counted.
    #[derive(Default)]
    struct Tracks {
        kept: Vec<GridTrack>,
        count: u32,
    }

    impl Tracks {
        fn push(&mut self, t: GridTrack) {
            if self.kept.len() < KEPT_TRACKS {
                self.kept.push(t);
            }
            self.count = (self.count + 1).min(MAX_TRACK_COUNT);
        }

        /// Appends `times` copies of `sub` without materialising more than the kept prefix.
        fn push_repeated(&mut self, sub: &Tracks, times: u32) {
            if sub.count == 0 {
                return;
            }
            for _ in 0..times {
                if self.kept.len() >= KEPT_TRACKS {
                    break;
                }
                let room = KEPT_TRACKS - self.kept.len();
                self.kept.extend(sub.kept.iter().copied().take(room));
            }
            self.count = self.count.saturating_add(sub.count.saturating_mul(times)).min(MAX_TRACK_COUNT);
        }
    }

    const KEPT_TRACKS: usize = MAX_GRID_TRACKS;
    const MAX_TRACK_COUNT: u32 = 1024;
    const MAX_REPEAT_DEPTH: usize = 8;

    fn starts_with_ignore_case(s: &str, prefix: &str) -> bool {
        s.as_bytes().get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
    }

    fn collect_tokens(input: &str, out: &mut Tracks, depth: usize) {
        let mut rest = input.trim();
        while !rest.is_empty() {
            if starts_with_ignore_case(rest, "repeat(") {
                if depth >= MAX_REPEAT_DEPTH {
                    return;
                }
                let mut paren_depth = 0usize;
                let mut end_idx = None;
                for (i, ch) in rest.char_indices() {
                    match ch {
                        '(' => paren_depth += 1,
                        ')' => {
                            paren_depth = paren_depth.saturating_sub(1);
                            if paren_depth == 0 {
                                end_idx = Some(i);
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                // An unclosed repeat() has no defined extent; stop rather than rescanning the tail per token.
                let Some(end) = end_idx else { return };
                let inner = &rest["repeat(".len()..end];
                if let Some((cnt_str, pat)) = inner.split_once(',') {
                    let cnt = cnt_str.trim().parse::<u32>().unwrap_or(1).min(64);
                    let mut sub = Tracks::default();
                    collect_tokens(pat, &mut sub, depth + 1);
                    out.push_repeated(&sub, cnt);
                }
                rest = rest[end + 1..].trim_start();
                continue;
            }
            if starts_with_ignore_case(rest, "minmax(") {
                // An unclosed minmax() has no defined extent; stop rather than rescanning the tail per token.
                let Some(end) = rest.find(')') else { return };
                out.push(parse_one(&rest[..=end]));
                rest = rest[end + 1..].trim_start();
                continue;
            }
            if let Some(ws) = rest.find(char::is_whitespace) {
                out.push(parse_one(&rest[..ws]));
                rest = rest[ws..].trim_start();
            } else {
                out.push(parse_one(rest));
                break;
            }
        }
    }

    let mut list = Tracks::default();
    collect_tokens(s, &mut list, 0);
    (list.count, GridTracks::from(list.kept))
}

fn parse_grid_auto_tracks(s: &str) -> GridAutoTracks {
    let t = s.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("NONE") {
        GridAutoTracks::None
    } else if t.eq_ignore_ascii_case("ROWS") {
        GridAutoTracks::Rows
    } else {
        let (count, tracks) = parse_grid_sizing(t);
        if count > 0 {
            GridAutoTracks::Track(tracks[0])
        } else {
            GridAutoTracks::Rows
        }
    }
}

/// Re-orders `old_tracks`, which follow the track ids `old_ids`, to follow `new_ids`. A new id the old list
/// lacks keeps an unsized slot.
fn permute_tracks_by_ids<S: AsRef<str>, T: AsRef<str>>(old_tracks: &GridTracks, old_ids: &[S], new_ids: &[T]) -> GridTracks {
    let mut permuted = GridTracks::default();
    for (new_idx, tid) in new_ids.iter().take(MAX_GRID_TRACKS).enumerate() {
        if let Some(old_idx) = old_ids.iter().position(|old| old.as_ref() == tid.as_ref()).filter(|&i| i < MAX_GRID_TRACKS) {
            permuted[new_idx] = old_tracks[old_idx];
        }
    }
    permuted
}

/// Gives an instance axis the component's track sizes when the instance sized none of its own, in the order of
/// the track ids the instance lists, so those ids keep describing the size slots.
fn inherit_track_sizes(own: &mut GridTracks, comp: &GridTracks, comp_ids: Option<&Vec<String>>, own_ids: Option<&Vec<String>>) {
    if !own.is_default() || comp.is_default() {
        return;
    }
    *own = match (comp_ids, own_ids) {
        (Some(c), Some(o)) if c != o => permute_tracks_by_ids(comp, c, o),
        _ => comp.clone(),
    };
}

fn frame_props(v: &Value) -> FrameProps {
    let dir = match fstr(v, "layoutMode") {
        Some("HORIZONTAL") => Some(LayoutDirection::Horizontal),
        Some("VERTICAL") => Some(LayoutDirection::Vertical),
        Some("GRID") => Some(LayoutDirection::Grid),
        _ => None,
    };
    let auto_layout = dir.map(|direction| {
        let align = |s: Option<&str>| match s {
            Some("CENTER") => LayoutAlign::Center,
            Some("MAX") => LayoutAlign::End,
            Some("SPACE_BETWEEN") => LayoutAlign::SpaceBetween,
            Some("SPACE_AROUND") => LayoutAlign::SpaceAround,
            Some("SPACE_EVENLY") => LayoutAlign::SpaceEvenly,
            Some("BASELINE") => LayoutAlign::Baseline,
            _ => LayoutAlign::Start,
        };
        let sizing = |s: Option<&str>| if s == Some("AUTO") { Sizing::Hug } else { Sizing::Fixed };
        let p = |k: &str| fnum(v, k).unwrap_or(0.0);
        let (sizing_cols, grid_col_tracks) = fstr(v, "gridColumnsSizing").map(parse_grid_sizing).unwrap_or_default();
        let (sizing_rows, grid_row_tracks) = fstr(v, "gridRowsSizing").map(parse_grid_sizing).unwrap_or_default();
        let grid_columns = v.get("gridColumns").and_then(Value::as_u64).map(|x| x as u32).filter(|&x| x > 0).unwrap_or(sizing_cols);
        let grid_rows = v.get("gridRows").and_then(Value::as_u64).map(|x| x as u32).filter(|&x| x > 0).unwrap_or(sizing_rows);
        let grid_auto_tracks = fstr(v, "gridAutoTracks").map(parse_grid_auto_tracks).unwrap_or_default();
        let wrap = fstr(v, "layoutWrap") == Some("WRAP");
        let item_spacing = p("itemSpacing");
        // An absent counter gap on a wrap frame is Figma's "Auto" line gap: it follows the item spacing.
        // An explicit value, zero included, is kept.
        let counter_spacing = fnum(v, "counterAxisSpacing");
        AutoLayout {
            direction,
            wrap,
            item_spacing,
            counter_spacing,
            padding: [p("paddingTop"), p("paddingRight"), p("paddingBottom"), p("paddingLeft")],
            primary_align: align(fstr(v, "primaryAxisAlignItems")),
            counter_align: align(fstr(v, "counterAxisAlignItems")),
            counter_align_content: if fstr(v, "counterAxisAlignContent") == Some("SPACE_BETWEEN") {
                CounterAlignContent::SpaceBetween
            } else {
                CounterAlignContent::Auto
            },
            layout_version: fnum(v, "stackLayoutVersion").map_or(0, |n| n.clamp(0.0, u8::MAX as f32) as u8),
            primary_sizing: sizing(fstr(v, "primaryAxisSizingMode")),
            counter_sizing: sizing(fstr(v, "counterAxisSizingMode")),
            stroke_included: fbool(v, "strokesIncludedInLayout").unwrap_or(false),
            reverse_z: fbool(v, "itemReverseZIndex").unwrap_or(false),
            grid_columns,
            grid_rows,
            grid_col_tracks,
            grid_row_tracks,
            grid_auto_tracks,
        }
    });
    FrameProps { clips_content: fbool(v, "clipsContent").unwrap_or(false), auto_layout, grids: farr(v, "layoutGrids").iter().filter_map(parse_grid).collect() }
}

fn text_props_with_run_sids(v: &Value) -> (TextProps, Vec<u32>) {
    let content = fstr(v, "characters").unwrap_or("").to_string();
    let mut style = TextStyle::default();
    let st = v.get("style");
    if let Some(st) = st {
        apply_type_style(&mut style, st);
    }
    if v.get("fills").is_some() {
        style.fills = parse_paints(v.get("fills"));
    }
    let mut auto = fstr(v, "textAutoResize").or_else(|| st.and_then(|s| fstr(s, "textAutoResize"))).map(auto_resize).unwrap_or(TextAutoResize::None);
    if fstr(v, "textTruncation").or_else(|| st.and_then(|s| fstr(s, "textTruncation"))) == Some("ENDING") {
        auto = TextAutoResize::Truncate;
    }
    let max_lines =
        v.get("maxLines").or_else(|| st.and_then(|s| s.get("maxLines"))).and_then(Value::as_u64).filter(|n| *n > 0).map(|n| n.min(u32::MAX as u64) as u32);
    let auto_rename = fbool(v, "autoRename").or_else(|| st.and_then(|s| fbool(s, "autoRename"))).unwrap_or(true);
    let decoration_skip_ink = fbool(v, "textDecorationSkipInk").or_else(|| st.and_then(|s| fbool(s, "textDecorationSkipInk"))).unwrap_or(true);

    let overrides: Vec<u64> = farr(v, "characterStyleOverrides").iter().map(|x| x.as_u64().unwrap_or(0)).collect();
    let (runs, run_sids) = build_runs_with_sids(&content, &style, &overrides, v.get("styleOverrideTable"));
    let text_wrap = match fstr(v, "textWrapStyle").or_else(|| st.and_then(|s| fstr(s, "textWrapStyle"))) {
        Some("BALANCE") => TextWrap::Balance,
        Some("PRETTY") => TextWrap::Pretty,
        _ => TextWrap::Auto,
    };
    let mut tp = TextProps { content, style, runs, auto_resize: auto, max_lines, auto_rename, decoration_skip_ink, text_wrap, ..Default::default() };
    // A text Studio saved from a scaled instance: its lengths are already scaled, only the factor comes back.
    if let Some(s) = fnum(v, "textUniformScale").filter(|s| s.is_finite() && *s > 0.0) {
        tp.uniform_scale = s;
    }
    if let Some(st) = st {
        crate::textfmt::apply_paragraph(&mut tp, st);
    }
    crate::textfmt::apply_lines(&mut tp, v);
    (tp, run_sids)
}

/// Style runs over byte ranges from per-UTF-16-unit override ids, and for each run it kept the override id Figma gave it. A
/// stretch the table has no entry for, or one with no characters, is no run and has no id.
fn build_runs_with_sids(content: &str, base: &TextStyle, overrides: &[u64], table: Option<&Value>) -> (Vec<TextRun>, Vec<u32>) {
    let mut runs = Vec::new();
    let mut sids = Vec::new();
    if overrides.iter().any(|&x| x != 0) {
        let offs = utf16_to_byte_offsets(content);
        let units = offs.len() - 1;
        let mut i = 0;
        while i < overrides.len().min(units) {
            let sid = overrides[i];
            let mut j = i + 1;
            while j < overrides.len().min(units) && overrides[j] == sid {
                j += 1;
            }
            if sid != 0 {
                if let Some(o) = table.and_then(|t| t.get(sid.to_string())) {
                    let mut rs = base.clone();
                    apply_type_style(&mut rs, o);
                    let (s, e) = (offs[i], offs[j]);
                    if e > s {
                        runs.push(TextRun { start: s, end: e, style: rs });
                        sids.push(u32::try_from(sid).unwrap_or(u32::MAX));
                    }
                }
            }
            i = j;
        }
    }
    (runs, sids)
}

/// A grid child's alignment key: `MIN` is Start. `None` for a value this model does not know.
fn parse_grid_child_align(s: &str) -> Option<GridChildAlign> {
    match s {
        "MIN" => Some(GridChildAlign::Start),
        "CENTER" => Some(GridChildAlign::Center),
        "MAX" | "END" => Some(GridChildAlign::End),
        "AUTO" => Some(GridChildAlign::Auto),
        _ => None,
    }
}

/// The key value that reads back as `a`. Start is `MIN`, never an omitted key: `AUTO` is enum 0, the schema
/// default, so a reader that skips an absent key turns an omitted Start into Auto.
pub(crate) fn grid_child_align_name(a: GridChildAlign) -> &'static str {
    match a {
        GridChildAlign::Start => "MIN",
        GridChildAlign::Center => "CENTER",
        GridChildAlign::End => "MAX",
        GridChildAlign::Auto => "AUTO",
    }
}

/// Whether a child's alignment keys are written: always under a grid, elsewhere only when they are not the Start
/// default (a flow child never reads them, so a Start there would only add two enum fields per node).
pub(crate) fn writes_grid_child_align(a: GridChildAlign, parent: Option<LayoutDirection>) -> bool {
    a != GridChildAlign::Start || parent == Some(LayoutDirection::Grid)
}

fn parse_align_self(s: Option<&str>) -> AlignSelf {
    match s {
        Some("MIN") => AlignSelf::Start,
        Some("CENTER") => AlignSelf::Center,
        Some("MAX") => AlignSelf::End,
        Some("STRETCH") => AlignSelf::Stretch,
        Some("BASELINE") => AlignSelf::Baseline,
        _ => AlignSelf::Auto,
    }
}

fn layout_child(v: &Value, parent: Option<LayoutDirection>, kind: &NodeKind) -> LayoutChild {
    let sizing = |s: Option<&str>| match s {
        Some("HUG") => Some(Sizing::Hug),
        Some("FILL") => Some(Sizing::Fill),
        Some("FIXED") => Some(Sizing::Fixed),
        _ => None,
    };
    let grow = fnum(v, "layoutGrow").unwrap_or(0.0);
    let u = |k: &str| v.get(k).and_then(Value::as_u64).map(|x| x as u16);
    // An omitted enum is its schema default and `GridChildAlign` defaults to AUTO, so a grid child that never set a
    // key follows the frame's alignment instead of sitting at the cell origin. Only a grid reads the keys; a child
    // anywhere else keeps the Start default, which is not saved.
    let unset_align = if parent == Some(LayoutDirection::Grid) { GridChildAlign::Auto } else { GridChildAlign::Start };
    let align = |k: &str| fstr(v, k).and_then(parse_grid_child_align).unwrap_or(unset_align);
    let mut lc = LayoutChild {
        absolute: fstr(v, "layoutPositioning") == Some("ABSOLUTE"),
        grow,
        align_self: parse_align_self(fstr(v, "layoutAlign")),
        min_w: fnum(v, "minWidth"),
        max_w: fnum(v, "maxWidth"),
        min_h: fnum(v, "minHeight"),
        max_h: fnum(v, "maxHeight"),
        grid_column: u("gridColumnAnchorIndex"),
        grid_row: u("gridRowAnchorIndex"),
        col_span: u("gridColumnSpan").unwrap_or(1).max(1),
        row_span: u("gridRowSpan").unwrap_or(1).max(1),
        grid_align_h: align("gridChildHorizontalAlign"),
        grid_align_v: align("gridChildVerticalAlign"),
        margin: [
            fnum(v, "stackChildMarginTop").unwrap_or(0.0),
            fnum(v, "stackChildMarginRight").unwrap_or(0.0),
            fnum(v, "stackChildMarginBottom").unwrap_or(0.0),
            fnum(v, "stackChildMarginLeft").unwrap_or(0.0),
        ],
        ..Default::default()
    };
    let (sh, sv) = (sizing(fstr(v, "layoutSizingHorizontal")), sizing(fstr(v, "layoutSizingVertical")));
    // Derive from the legacy fields when the explicit ones are absent.
    let mut h = Sizing::Fixed;
    let mut vt = Sizing::Fixed;
    let own_hug = |dir_h: bool| -> bool {
        match kind {
            NodeKind::Text(t) => match t.auto_resize {
                TextAutoResize::WidthAndHeight => true,
                TextAutoResize::Height => !dir_h,
                _ => false,
            },
            k => k.frame_props().and_then(|f| f.auto_layout.as_ref()).is_some_and(|al| al.sizing_along(dir_h) == Sizing::Hug),
        }
    };
    if own_hug(true) {
        h = Sizing::Hug;
    }
    if own_hug(false) {
        vt = Sizing::Hug;
    }
    if let Some(dir) = parent {
        let stretch = fstr(v, "layoutAlign") == Some("STRETCH");
        let (prim_fill, counter_fill) = (grow > 0.0, stretch);
        match dir {
            LayoutDirection::Horizontal | LayoutDirection::Grid => {
                if prim_fill {
                    h = Sizing::Fill;
                }
                if counter_fill {
                    vt = Sizing::Fill;
                }
            }
            LayoutDirection::Vertical => {
                if prim_fill {
                    vt = Sizing::Fill;
                }
                if counter_fill {
                    h = Sizing::Fill;
                }
            }
        }
    }
    lc.horizontal = sh.unwrap_or(h);
    lc.vertical = sv.unwrap_or(vt);
    lc
}

/// Every `imageRef` used by fills, strokes and text styles, sorted and deduplicated.
pub fn image_refs(doc: &Document) -> Vec<String> {
    let mut set = BTreeSet::new();
    let mut add = |ps: &[Paint]| {
        for p in ps {
            if let PaintKind::Image { image_ref, .. } = &p.kind {
                set.insert(image_ref.clone());
            }
        }
    };
    for n in doc.nodes.values() {
        add(&n.fills);
        add(&n.stroke.paints);
        if let NodeKind::Text(t) = &n.kind {
            add(&t.style.fills);
            for r in &t.runs {
                add(&r.style.fills);
            }
        }
    }
    for s in doc.styles.values() {
        match s {
            Style::Fill(p) => add(p),
            Style::Text(t) => add(&t.fills),
            _ => {}
        }
    }
    set.into_iter().collect()
}

#[cfg(test)]
mod expand_depth_tests {
    use super::*;
    use serde_json::json;

    /// Component `C{i}` holds an instance of `C{i+1}`; an instance of `C0` sits at the end.
    fn component_chain(len: usize) -> Value {
        let mut kids = Vec::new();
        for i in 0..len {
            let inner = if i + 1 < len {
                json!({"id": format!("{}:2", i + 10), "name": "N", "type": "INSTANCE", "componentId": format!("{}:1", i + 11), "size": {"x": 4, "y": 4}})
            } else {
                json!({"id": format!("{}:2", i + 10), "name": "Dot", "type": "RECTANGLE", "size": {"x": 4, "y": 4}})
            };
            kids.push(json!({"id": format!("{}:1", i + 10), "name": format!("C{i}"), "type": "COMPONENT", "size": {"x": 4, "y": 4}, "children": [inner]}));
        }
        kids.push(json!({"id": "1:1", "name": "Use", "type": "INSTANCE", "componentId": "10:1", "size": {"x": 4, "y": 4}}));
        json!({"document": {"type": "DOCUMENT", "children": [{"id": "0:1", "type": "CANVAS", "children": kids}]}})
    }

    fn subtree_of_named(doc: &Document, name: &str) -> Vec<String> {
        let root = doc.nodes.values().find(|n| n.name == name).unwrap_or_else(|| panic!("no node named {name}")).id;
        let mut out = Vec::new();
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let n = doc.get(id).unwrap();
            out.push(n.name.clone());
            stack.extend(n.children.iter().copied());
        }
        out
    }

    #[test]
    fn deep_component_chain_expands_completely() {
        // Use -> C0 -> C1 -> ... -> C(len-1) -> Dot: every link must be expanded before it is cloned, however deep.
        for len in [70usize, 100, 200, 400] {
            let doc = import_rest_value(&component_chain(len), true).unwrap();
            let names = subtree_of_named(&doc, "Use");
            assert_eq!(names.len(), len + 1, "chain of {len}");
            assert!(names.iter().any(|n| n == "Dot"), "chain of {len} lost its leaf");
        }
    }

    #[test]
    fn component_cycles_still_terminate() {
        // C0 holds an instance of C1 and C1 an instance of C0.
        let doc = json!({"document": {"type": "DOCUMENT", "children": [{"id": "0:1", "type": "CANVAS", "children": [
            {"id": "10:1", "name": "C0", "type": "COMPONENT", "size": {"x": 4, "y": 4}, "children": [
                {"id": "10:2", "name": "toC1", "type": "INSTANCE", "componentId": "11:1", "size": {"x": 4, "y": 4}}]},
            {"id": "11:1", "name": "C1", "type": "COMPONENT", "size": {"x": 4, "y": 4}, "children": [
                {"id": "11:2", "name": "toC0", "type": "INSTANCE", "componentId": "10:1", "size": {"x": 4, "y": 4}}]},
            {"id": "1:1", "name": "Use", "type": "INSTANCE", "componentId": "10:1", "size": {"x": 4, "y": 4}}]}]}});
        let imported = import_rest_value(&doc, true).unwrap();
        assert!(imported.nodes.len() < 50, "{}", imported.nodes.len());
    }

    #[test]
    fn long_component_chain_expands_without_exhausting_the_stack() {
        // A small stack stands in for a very long chain; the old recursion needed a frame pair per link.
        let handle = std::thread::Builder::new()
            .stack_size(512 * 1024)
            .spawn(|| {
                let doc = import_rest_value(&component_chain(700), true).unwrap();
                assert!(doc.nodes.len() > 700);
            })
            .unwrap();
        handle.join().expect("import must not overflow the stack");
    }

    /// `C{i}` holds an instance `X` of the holder `H`, whose own instance `S` is bound to the instance-swap property
    /// `p`; `X` sets `p` to `C{i+1}` (the last one to the plain component `B`). Expanding `X` therefore swaps `S`
    /// for `C{i+1}`, which first needs `C{i+1}`'s own `X` expanded, and so on down the whole chain.
    fn instance_swap_chain(len: usize) -> Value {
        let size = json!({"x": 4, "y": 4});
        let mut kids = vec![
            json!({"id": "4:1", "name": "B", "type": "COMPONENT", "size": size}),
            json!({"id": "5:1", "name": "H", "type": "COMPONENT", "size": size, "children": [
                {"id": "5:2", "name": "S", "type": "INSTANCE", "componentId": "4:1", "size": size,
                 "componentPropertyReferences": {"mainComponent": "p"}}]}),
        ];
        for i in 0..len {
            let next = if i + 1 < len { format!("{}:1", i + 11) } else { "4:1".to_string() };
            kids.push(json!({"id": format!("{}:1", i + 10), "name": format!("C{i}"), "type": "COMPONENT", "size": size, "children": [
                {"id": format!("{}:2", i + 10), "name": "X", "type": "INSTANCE", "componentId": "5:1", "size": size,
                 "componentProperties": {"p": {"type": "INSTANCE_SWAP", "value": next}}}]}));
        }
        kids.push(json!({"id": "1:1", "name": "Use", "type": "INSTANCE", "componentId": "10:1", "size": size}));
        json!({"document": {"type": "DOCUMENT", "children": [{"id": "0:1", "type": "CANVAS", "children": kids}]}})
    }

    /// A shell component contains an icon instance. Swapping that nested instance
    /// must update its layer name to the selected component's name, just as Figma
    /// does in the Layers panel.
    fn nested_instance_swap_names() -> Value {
        let size = json!({"x": 16, "y": 16});
        json!({
            "document": {"type": "DOCUMENT", "children": [{
                "id": "0:1", "type": "CANVAS", "name": "Page 1", "children": [
                    {"id": "10:1", "name": "home-line", "type": "COMPONENT", "size": size,
                     "children": [{"id": "10:2", "name": "home-path", "type": "RECTANGLE", "size": size}]},
                    {"id": "11:1", "name": "settings-01", "type": "COMPONENT", "size": size,
                     "children": [{"id": "11:2", "name": "settings-path", "type": "RECTANGLE", "size": size}]},
                    {"id": "12:1", "name": "Sidebar", "type": "COMPONENT", "size": size,
                     "children": [{"id": "12:2", "name": "home-line", "type": "INSTANCE", "componentId": "10:1", "size": size}]},
                    {"id": "1:1", "name": "Sidebar use", "type": "INSTANCE", "componentId": "12:1", "size": size,
                     "_overrides": [{"path": ["12:2"], "set": {"componentId": "11:1"}}]}
                ]
            }]}
        })
    }

    /// REST files can carry the nested instance's custom name separately from
    /// the component swap metadata. The custom name must survive the swap.
    fn nested_instance_swap_rest_name_override() -> Value {
        let size = json!({"x": 16, "y": 16});
        json!({
            "document": {"type": "DOCUMENT", "children": [{
                "id": "0:1", "type": "CANVAS", "name": "Page 1", "children": [
                    {"id": "10:1", "name": "home-line", "type": "COMPONENT", "size": size,
                     "children": [{"id": "10:2", "name": "home-path", "type": "RECTANGLE", "size": size}]},
                    {"id": "11:1", "name": "settings-01", "type": "COMPONENT", "size": size,
                     "children": [{"id": "11:2", "name": "settings-path", "type": "RECTANGLE", "size": size}]},
                    {"id": "12:1", "name": "Sidebar", "type": "COMPONENT", "size": size,
                     "children": [{"id": "12:2", "name": "home-line", "type": "INSTANCE", "componentId": "10:1", "size": size}]},
                    {"id": "1:1", "name": "Sidebar use", "type": "INSTANCE", "componentId": "12:1", "size": size,
                     "overrides": [{"id": "I1:1;12:2", "overriddenFields": ["name"]}],
                     "_overrides": [{"path": ["12:2"], "set": {"componentId": "11:1"}}],
                     "children": [{"id": "I1:1;12:2", "name": "Sidebar icon", "type": "INSTANCE", "componentId": "10:1", "size": size}]}
                ]
            }]}
        })
    }

    /// Same chain, but each `X` swaps `S` through an instance override (`_overrides` with a `componentId`) rather
    /// than through a component property.
    fn override_swap_chain(len: usize) -> Value {
        let size = json!({"x": 4, "y": 4});
        let mut kids = vec![
            json!({"id": "4:1", "name": "B", "type": "COMPONENT", "size": size}),
            json!({"id": "5:1", "name": "H", "type": "COMPONENT", "size": size, "children": [
                {"id": "5:2", "name": "S", "type": "INSTANCE", "componentId": "4:1", "size": size}]}),
        ];
        for i in 0..len {
            let next = if i + 1 < len { format!("{}:1", i + 11) } else { "4:1".to_string() };
            kids.push(json!({"id": format!("{}:1", i + 10), "name": format!("C{i}"), "type": "COMPONENT", "size": size, "children": [
                {"id": format!("{}:2", i + 10), "name": "X", "type": "INSTANCE", "componentId": "5:1", "size": size,
                 "_overrides": [{"path": ["5:2"], "set": {"componentId": next}}]}]}));
        }
        kids.push(json!({"id": "1:1", "name": "Use", "type": "INSTANCE", "componentId": "10:1", "size": size}));
        json!({"document": {"type": "DOCUMENT", "children": [{"id": "0:1", "type": "CANVAS", "children": kids}]}})
    }

    /// Nesting depth of the deepest node below the node named `name` (iterative: the document's own `walk` recurses).
    fn depth_below_named(doc: &Document, name: &str) -> usize {
        let root = doc.nodes.values().find(|n| n.name == name).unwrap_or_else(|| panic!("no node named {name}")).id;
        let (mut deepest, mut stack) = (0, vec![(root, 0usize)]);
        while let Some((id, depth)) = stack.pop() {
            deepest = deepest.max(depth);
            stack.extend(doc.get(id).unwrap().children.iter().map(|&c| (c, depth + 1)));
        }
        deepest
    }

    #[test]
    fn instance_swap_chain_expands_completely() {
        // Use -> X -> S(swapped to C1) -> X -> S(swapped to C2) -> ... -> S(swapped to B): two nodes per link.
        for len in [3usize, 20, 80] {
            let doc = import_rest_value(&instance_swap_chain(len), true).unwrap();
            assert_eq!(subtree_of_named(&doc, "Use").len(), 2 * len + 1, "chain of {len}");
            assert_eq!(depth_below_named(&doc, "Use"), 2 * len, "chain of {len}");
        }
    }

    #[test]
    fn nested_instance_swap_uses_target_component_name() {
        let doc = import_rest_value(&nested_instance_swap_names(), true).unwrap();
        let use_node = doc.nodes.values().find(|n| n.name == "Sidebar use").expect("instance use");
        let swapped = use_node.children.iter().find_map(|id| doc.get(*id)).expect("swapped nested instance");
        assert!(matches!(swapped.kind, NodeKind::Instance { component: Some(_), .. }));
        assert_eq!(swapped.name, "settings-01");
        assert!(swapped.children.iter().any(|id| doc.get(*id).is_some_and(|n| n.name == "settings-path")));
    }

    #[test]
    fn nested_instance_swap_preserves_rest_name_override() {
        let doc = import_rest_value(&nested_instance_swap_rest_name_override(), true).unwrap();
        let use_node = doc.nodes.values().find(|n| n.name == "Sidebar use").expect("instance use");
        let swapped = use_node.children.iter().find_map(|id| doc.get(*id)).expect("swapped nested instance");
        assert!(matches!(swapped.kind, NodeKind::Instance { component: Some(_), .. }));
        assert_eq!(swapped.name, "Sidebar icon");
        assert!(swapped.component.overrides.contains(&OverrideField::Name));
        assert!(swapped.children.iter().any(|id| doc.get(*id).is_some_and(|n| n.name == "settings-path")));
    }

    #[test]
    fn override_swap_chain_expands_completely_and_on_a_small_stack() {
        for len in [3usize, 20, 80] {
            let doc = import_rest_value(&override_swap_chain(len), true).unwrap();
            assert_eq!(subtree_of_named(&doc, "Use").len(), 2 * len + 1, "chain of {len}");
        }
        let handle = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(|| {
                let doc = import_rest_value(&override_swap_chain(300), true).unwrap();
                assert_eq!(subtree_of_named(&doc, "Use").len(), 2 * 300 + 1);
            })
            .unwrap();
        handle.join().expect("import must not overflow the stack");
    }

    #[test]
    fn long_instance_swap_chain_expands_without_exhausting_the_stack() {
        // Swapping an instance used to expand the new component's contents from inside the swap itself, one
        // frame group per link, so a long chain of swaps overflowed even though plain nesting no longer did.
        let handle = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(|| {
                let doc = import_rest_value(&instance_swap_chain(300), true).unwrap();
                assert_eq!(subtree_of_named(&doc, "Use").len(), 2 * 300 + 1);
            })
            .unwrap();
        handle.join().expect("import must not overflow the stack");
    }

    fn chained_links_test_params() -> (usize, usize, usize) {
        (500, 80_000, 101)
    }

    #[test]
    fn chained_links_stop_at_the_global_clone_budget() {
        assert_eq!(MAX_IMPORT_CLONES, 8_000_000);
        let (chain_len, budget, expected_unexpanded) = chained_links_test_params();
        assert!(budget <= 100_000, "chained_links_stop_at_the_global_clone_budget must stay <= 100,000 clones in CI (got {budget})");
        // 500-link chain: without a global budget this clones 125,250 nodes; with budget 80,000
        // it stops at 80,000 cloned nodes (never exceeding the budget) and leaves 101 instances empty.
        let chain = component_chain(chain_len);
        let base_nodes = 1 + 2 * chain_len + 1; // page + len*(comp + inner) + Use
        let started = std::time::Instant::now();
        let (doc, report) = import_rest_value_with_blobs_and_budget(&chain, true, &[], None, budget, true).unwrap();
        let elapsed = started.elapsed();
        let cloned = doc.nodes.len().saturating_sub(base_nodes);
        assert!(cloned <= budget, "cloned {cloned} > {budget}");
        assert_eq!(cloned, budget);
        assert_eq!(report.instances_left_unexpanded, expected_unexpanded);
        // The count asserts above prove the budget stops cloning; wall time is bounded in release builds only.
        if !cfg!(debug_assertions) {
            assert!(elapsed.as_secs() < 15, "chain took {elapsed:?}");
        }
    }

    #[test]
    fn a_budgeted_import_is_deterministic() {
        let json = component_chain(120).to_string();
        let (doc_a, rep_a) = import_rest_json_with_budget(&json, 1_000).unwrap();
        let (doc_b, rep_b) = import_rest_json_with_budget(&json, 1_000).unwrap();
        assert_eq!(rep_a, rep_b);
        assert!(rep_a.instances_left_unexpanded > 0);
        assert_eq!(doc_a.nodes, doc_b.nodes);
        assert_eq!(doc_a.pages, doc_b.pages);
        assert_eq!(doc_a.peek_next_id(), doc_b.peek_next_id());

        // Exact boundary (edge case 2): budget reached right at the end of an instance (1 + 2 + 3 = 6).
        // The 3rd instance completes; the 4th does not start.
        let json10 = component_chain(10).to_string();
        let (_doc_exact, rep_exact) = import_rest_json_with_budget(&json10, 6).unwrap();
        assert_eq!(rep_exact.instances_left_unexpanded, 7);

        // Mid-instance boundary: when budget stops cloning inside an instance whose child is a nested instance,
        // total cloned nodes never exceed budget and the cloned empty nested instance is also counted in report.
        let (mut doc_mid, rep_mid) = import_rest_json_with_budget(&json10, 5).unwrap();
        let base_10 = 1 + 2 * 10 + 1;
        assert_eq!(doc_mid.nodes.len().saturating_sub(base_10), 5);
        let empty_instances =
            doc_mid.nodes.values().filter(|n| matches!(n.kind, NodeKind::Instance { component: Some(_), .. }) && n.children.is_empty()).count();
        assert_eq!(rep_mid.instances_left_unexpanded, empty_instances);
        assert!(doc_mid.validate_and_repair().is_clean());
    }

    #[test]
    fn deferred_page_hydration_counts_skipped_instances_and_propagates_id_exhaustion() {
        // Multi-page .fig import (!blobs.is_empty() && pages.len() > 1):
        // Page 1 has >= 50 nodes (and is largest) with a single leaf component C0 (1 child, 0 nested instances, so
        // expand_nested clones 0 nodes). Page 2 has 10 instances of C0 (10 clones needed > budget 6).
        let mut p1_children: Vec<Value> =
            (0..55).map(|i| json!({"id": format!("1:{i}"), "name": format!("R{i}"), "type": "RECTANGLE", "size": {"x": 4, "y": 4}})).collect();
        p1_children.push(json!({
            "id": "10:1", "name": "C0", "type": "COMPONENT", "size": {"x": 4, "y": 4},
            "children": [{"id": "10:2", "name": "Dot", "type": "RECTANGLE", "size": {"x": 4, "y": 4}}]
        }));
        let p2_children: Vec<Value> = (0..10)
            .map(|i| json!({"id": format!("2:{i}"), "name": format!("Use{i}"), "type": "INSTANCE", "componentId": "10:1", "size": {"x": 4, "y": 4}}))
            .collect();
        let multi_page = json!({
            "document": {
                "type": "DOCUMENT",
                "children": [
                    {"id": "0:1", "name": "Page 1", "type": "CANVAS", "children": p1_children},
                    {"id": "0:2", "name": "Page 2", "type": "CANVAS", "children": p2_children}
                ]
            }
        });
        let (mut doc, rep) = import_rest_value_with_blobs_and_budget(&multi_page, true, &[&[0u8][..]], None, 6, true).unwrap();
        assert_eq!(rep.instances_left_unexpanded, 4, "deferred page instances exceeding budget must be reported in ImportReport");
        assert!(doc.validate_and_repair().is_clean());

        // Also test DeferredFigHydrator::hydrate_page directly when node IDs exhaust mid-page:
        // The first instance on the page would succeed (u64::MAX - 1 -> u64::MAX), and the second instance
        // hits u64::MAX overflow. hydrate_page must roll back the partial mutation and record the error.
        let mut doc_h = Document::new("deferred_overflow");
        let p1 = doc_h.add_page("Page 1");
        let p2 = doc_h.add_page("Page 2");
        let comp_id = NodeId(10);
        let mut comp = Node::new(comp_id, NodeKind::Component(FrameProps::default()));
        let child_id = NodeId(11);
        let mut child = Node::new(child_id, NodeKind::Rectangle);
        child.parent = Some(comp_id);
        comp.children.push(child_id);
        comp.parent = Some(p1);
        let inst1 = NodeId(20);
        let mut i1 = Node::new(inst1, NodeKind::Instance { frame: FrameProps::default(), component: Some(comp_id), component_key: None });
        i1.parent = Some(p2);
        let inst2 = NodeId(21);
        let mut i2 = Node::new(inst2, NodeKind::Instance { frame: FrameProps::default(), component: Some(comp_id), component_key: None });
        i2.parent = Some(p2);
        doc_h.get_mut(p1).unwrap().children.push(comp_id);
        doc_h.get_mut(p2).unwrap().children.extend([inst1, inst2]);
        doc_h.nodes.insert(comp_id, comp);
        doc_h.nodes.insert(child_id, child);
        doc_h.nodes.insert(inst1, i1);
        doc_h.nodes.insert(inst2, i2);
        doc_h.reserve_ids(inst2);

        let mut pending_by_page = HashMap::new();
        pending_by_page.insert(p2, vec![inst1, inst2]);
        let mut hydrated_pages = HashSet::new();
        hydrated_pages.insert(p1);
        let mut targets = BTreeMap::new();
        targets.insert(inst1, comp_id);
        targets.insert(inst2, comp_id);
        let hydrator = DeferredFigHydrator {
            pending_by_page,
            hydrated_pages,
            targets,
            done: BTreeSet::new(),
            ids: BTreeMap::new(),
            overrides: BTreeMap::new(),
            override_keys: HashMap::new(),
            col_anchor_guids: HashMap::new(),
            row_anchor_guids: HashMap::new(),
            grid_col_track_ids: HashMap::new(),
            grid_row_track_ids: HashMap::new(),
            no_auto_layout: HashSet::new(),
            copy_run_sids: HashMap::new(),
            copy_layer_decoration: HashMap::new(),
            scales: BTreeMap::new(),
            path_cache: HashMap::new(),
            blob_cache: HashMap::new(),
            expanded_comps: HashSet::new(),
            text_style_ids: Default::default(),
            next_clone: u64::MAX - 1,
            clone_budget_total: MAX_IMPORT_CLONES,
            cloned_nodes: 0,
            budget_exhausted: false,
            unexpanded_instances: BTreeSet::new(),
            last_error: None,
            instance_roots: HashMap::new(),
            main_trust: Default::default(),
            derived_outlines: HashMap::new(),
            swap_mains_of: HashMap::new(),
            self_digests: HashMap::new(),
            layout_inputs_at_open: 0,
            staged_copies: HashMap::new(),
            page_nodes: HashMap::new(),
            self_weak: std::sync::Weak::new(),
            live_stash_count: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            live_stash_records: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            dropped_duplicate_records: 0,
            _layout_snapshots: crate::instance_self_digest::LayoutSnapshotLease::default(),
        };
        doc_h.page_hydrator = Some(std::sync::Arc::new(std::sync::Mutex::new(hydrator)));
        assert!(!doc_h.ensure_page_hydrated(p2), "hydration that hits u64::MAX must fail cleanly");
        assert!(doc_h.get(inst1).unwrap().children.is_empty(), "partial expansion on inst1 must be rolled back on error");
        assert!(doc_h.get(inst2).unwrap().children.is_empty());
        assert!(doc_h.validate_and_repair().is_clean());
        let err = doc_h.hydration_error().expect("hydration error must be recorded");
        assert!(err.contains("node id space exhausted"), "{err}");

        // Also verify DeferredFigHydrator::hydrate_page records unexpanded_instances when clone_budget_total is hit.
        let mut pending_b = HashMap::new();
        pending_b.insert(p2, vec![inst1, inst2]);
        let mut hydrated_b = HashSet::new();
        hydrated_b.insert(p1);
        let mut targets_b = BTreeMap::new();
        targets_b.insert(inst1, comp_id);
        targets_b.insert(inst2, comp_id);
        let hydrator_b = DeferredFigHydrator {
            pending_by_page: pending_b,
            hydrated_pages: hydrated_b,
            targets: targets_b,
            done: BTreeSet::new(),
            ids: BTreeMap::new(),
            overrides: BTreeMap::new(),
            override_keys: HashMap::new(),
            col_anchor_guids: HashMap::new(),
            row_anchor_guids: HashMap::new(),
            grid_col_track_ids: HashMap::new(),
            grid_row_track_ids: HashMap::new(),
            no_auto_layout: HashSet::new(),
            copy_run_sids: HashMap::new(),
            copy_layer_decoration: HashMap::new(),
            scales: BTreeMap::new(),
            path_cache: HashMap::new(),
            blob_cache: HashMap::new(),
            expanded_comps: HashSet::new(),
            text_style_ids: Default::default(),
            next_clone: 100,
            clone_budget_total: 1,
            cloned_nodes: 0,
            budget_exhausted: false,
            unexpanded_instances: BTreeSet::new(),
            last_error: None,
            instance_roots: HashMap::new(),
            main_trust: Default::default(),
            derived_outlines: HashMap::new(),
            swap_mains_of: HashMap::new(),
            self_digests: HashMap::new(),
            layout_inputs_at_open: 0,
            staged_copies: HashMap::new(),
            page_nodes: HashMap::new(),
            self_weak: std::sync::Weak::new(),
            live_stash_count: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            live_stash_records: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            dropped_duplicate_records: 0,
            _layout_snapshots: crate::instance_self_digest::LayoutSnapshotLease::default(),
        };
        doc_h.page_hydrator = Some(std::sync::Arc::new(std::sync::Mutex::new(hydrator_b)));
        assert!(doc_h.ensure_page_hydrated(p2));
        assert_eq!(doc_h.get(inst1).unwrap().children.len(), 1);
        assert!(doc_h.get(inst2).unwrap().children.is_empty());
        assert_eq!(doc_h.hydration_unexpanded_instances(), 1);
        assert_eq!(doc_h.take_hydration_unexpanded_instances(), 1);
        assert_eq!(doc_h.hydration_unexpanded_instances(), 0);
    }

    fn scratch_nested_instance_doc(
        next_clone: u64,
        clone_budget_total: usize,
    ) -> (Document, std::sync::Arc<std::sync::Mutex<DeferredFigHydrator>>, NodeId, NodeId, NodeId, NodeId) {
        let mut doc = Document::new("scratch_miss_ids");
        let p1 = doc.add_page("Page 1");
        let p2 = doc.add_page("Page 2");
        let leaf_comp = NodeId(10);
        let mut c_leaf = Node::new(leaf_comp, NodeKind::Component(FrameProps::default()));
        let leaf_rect = NodeId(11);
        let mut r_leaf = Node::new(leaf_rect, NodeKind::Rectangle);
        r_leaf.parent = Some(leaf_comp);
        c_leaf.children.push(leaf_rect);
        c_leaf.parent = Some(p1);

        let inner_comp = NodeId(12);
        let mut c_inner = Node::new(inner_comp, NodeKind::Component(FrameProps::default()));
        let staged_inst_src = NodeId(13);
        let mut i_staged = Node::new(staged_inst_src, NodeKind::Instance { frame: FrameProps::default(), component: Some(leaf_comp), component_key: None });
        let staged_inst_child = NodeId(14);
        let mut r_staged = Node::new(staged_inst_child, NodeKind::Rectangle);
        r_staged.parent = Some(staged_inst_src);
        r_staged.component.source = Some(leaf_rect);
        i_staged.children.push(staged_inst_child);
        i_staged.parent = Some(inner_comp);
        c_inner.children.push(staged_inst_src);
        c_inner.parent = Some(p1);

        let outer_comp = NodeId(20);
        let mut c_outer = Node::new(outer_comp, NodeKind::Component(FrameProps::default()));
        let nested_inst = NodeId(21);
        let mut i_nested = Node::new(nested_inst, NodeKind::Instance { frame: FrameProps::default(), component: Some(inner_comp), component_key: None });
        i_nested.parent = Some(outer_comp);
        c_outer.children.push(nested_inst);
        c_outer.parent = Some(p2);

        doc.get_mut(p1).unwrap().children.extend([leaf_comp, inner_comp]);
        doc.get_mut(p2).unwrap().children.push(outer_comp);
        doc.nodes.insert(leaf_comp, c_leaf);
        doc.nodes.insert(leaf_rect, r_leaf);
        doc.nodes.insert(inner_comp, c_inner);
        doc.nodes.insert(staged_inst_src, i_staged);
        doc.nodes.insert(staged_inst_child, r_staged);
        doc.nodes.insert(outer_comp, c_outer);
        doc.nodes.insert(nested_inst, i_nested);
        doc.reserve_ids(nested_inst);

        let mut pending_by_page = HashMap::new();
        pending_by_page.insert(p2, vec![nested_inst]);
        let mut hydrated_pages = HashSet::new();
        hydrated_pages.insert(p1);
        let mut targets = BTreeMap::new();
        targets.insert(nested_inst, inner_comp);
        let mut expanded_comps = HashSet::new();
        expanded_comps.insert(leaf_comp);
        expanded_comps.insert(inner_comp);
        let hydrator = std::sync::Arc::new(std::sync::Mutex::new(DeferredFigHydrator {
            pending_by_page,
            hydrated_pages,
            targets,
            done: BTreeSet::new(),
            ids: BTreeMap::new(),
            overrides: BTreeMap::new(),
            override_keys: HashMap::new(),
            col_anchor_guids: HashMap::new(),
            row_anchor_guids: HashMap::new(),
            grid_col_track_ids: HashMap::new(),
            grid_row_track_ids: HashMap::new(),
            no_auto_layout: HashSet::new(),
            copy_run_sids: HashMap::new(),
            copy_layer_decoration: HashMap::new(),
            scales: BTreeMap::new(),
            path_cache: HashMap::new(),
            blob_cache: HashMap::new(),
            expanded_comps,
            text_style_ids: Default::default(),
            next_clone,
            clone_budget_total,
            cloned_nodes: 0,
            budget_exhausted: false,
            unexpanded_instances: BTreeSet::new(),
            last_error: None,
            instance_roots: HashMap::new(),
            main_trust: Default::default(),
            derived_outlines: HashMap::new(),
            swap_mains_of: HashMap::new(),
            self_digests: HashMap::new(),
            layout_inputs_at_open: 0,
            staged_copies: HashMap::new(),
            page_nodes: HashMap::new(),
            self_weak: std::sync::Weak::new(),
            live_stash_count: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            live_stash_records: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            dropped_duplicate_records: 0,
            _layout_snapshots: crate::instance_self_digest::LayoutSnapshotLease::default(),
        }));
        doc.page_hydrator = Some(hydrator.clone());
        (doc, hydrator, p1, p2, outer_comp, nested_inst)
    }

    #[test]
    fn scratch_budget_stop_after_staging_instance_records_live_id_without_alloc_collision() {
        // Budget 1 clones `staged_inst_src` into `staged[0]` (allocating scratch id 22) and then trips
        // when popping `staged_inst_child` (`parent_idx = Some(0)`), which inserts the staged scratch
        // instance id into `cx.unexpanded_instances`. Because the scratch document is discarded, the
        // hydrator must record the live pending instance id (`nested_inst`, 21) so a following `alloc_id`
        // does not collide with the miss set.
        let (mut doc, hydrator, p1, _p2, outer_comp, nested_inst) = scratch_nested_instance_doc(22, 1);
        let cmd = designos_doc::create_instance(&mut doc, outer_comp, p1, Vec2::ZERO);
        let inserted_ids: Vec<NodeId> = match &cmd {
            designos_doc::Command::Insert { nodes, .. } => nodes.iter().map(|n| n.id).collect(),
            _ => panic!("expected Insert"),
        };
        cmd.apply(&mut doc).unwrap();
        let next_id = doc.alloc_id();

        let recorded = hydrator.lock().unwrap().unexpanded_instances.clone();
        assert_eq!(recorded, BTreeSet::from([nested_inst]), "recorded miss ids must be the live pending instance ids");
        for id in inserted_ids.iter().copied().chain(std::iter::once(next_id)) {
            assert!(!recorded.contains(&id), "allocated id {id:?} collided with recorded miss set {recorded:?}");
        }
        assert_eq!(doc.hydration_unexpanded_instances(), 1);
        assert!(doc.hydration_error().is_none());

        let cmd2 = designos_doc::create_instance(&mut doc, outer_comp, p1, Vec2::ZERO);
        cmd2.apply(&mut doc).unwrap();
        assert_eq!(
            hydrator.lock().unwrap().unexpanded_instances,
            BTreeSet::from([nested_inst]),
            "repeated scratch budget stops must deduplicate on the live pending instance id"
        );
        assert_eq!(doc.hydration_unexpanded_instances(), 1);
    }

    #[test]
    fn scratch_id_exhaustion_counts_miss_with_live_id() {
        let (mut doc, hydrator, p1, _p2, outer_comp, nested_inst) = scratch_nested_instance_doc(u64::MAX, MAX_IMPORT_CLONES);
        let cmd = designos_doc::create_instance(&mut doc, outer_comp, p1, Vec2::ZERO);
        cmd.apply(&mut doc).unwrap();

        let recorded = hydrator.lock().unwrap().unexpanded_instances.clone();
        assert_eq!(recorded, BTreeSet::from([nested_inst]), "id-space exhaustion during scratch expansion must record the live pending instance id");
        assert_eq!(doc.hydration_unexpanded_instances(), 1);
        assert!(doc.hydration_error().is_none());
    }

    #[test]
    fn an_unexpanded_instance_survives_a_fig_round_trip() {
        let json = component_chain(10).to_string();
        let (doc, rep) = import_rest_json_with_budget(&json, 6).unwrap();
        assert_eq!(rep.instances_left_unexpanded, 7);
        let use_node = doc.nodes.values().find(|n| n.name == "Use").unwrap();
        assert!(use_node.children.is_empty(), "outer instance must remain unexpanded");
        let c0_id = doc.nodes.values().find(|n| n.name == "C0").unwrap().id;
        assert!(matches!(use_node.kind, NodeKind::Instance { component: Some(c), .. } if c == c0_id));

        let fig_bytes = crate::export_fig(&doc).unwrap();
        let (reimported, _rep2) = crate::import_fig_with_budget(&fig_bytes, 0).unwrap();
        let use_after = reimported.nodes.values().find(|n| n.name == "Use").unwrap();
        let c0_after = reimported.nodes.values().find(|n| n.name == "C0").unwrap().id;
        assert!(matches!(use_after.kind, NodeKind::Instance { component: Some(c), .. } if c == c0_after));
    }

    #[test]
    fn per_instance_budget_still_applies() {
        let leaves: Vec<Value> = (0..50_020).map(|i| json!({"id": format!("2:{i}"), "name": "L", "type": "RECTANGLE", "size": {"x": 2, "y": 2}})).collect();
        let doc_json = json!({"document": {"type": "DOCUMENT", "children": [{"id": "0:1", "type": "CANVAS", "children": [
            {"id": "1:1", "name": "HugeComp", "type": "COMPONENT", "size": {"x": 10, "y": 10}, "children": leaves},
            {"id": "1:2", "name": "HugeInst", "type": "INSTANCE", "componentId": "1:1", "size": {"x": 10, "y": 10}}
        ]}]}});
        let (doc, rep) = import_rest_value_with_blobs_and_budget(&doc_json, true, &[], None, MAX_IMPORT_CLONES, true).unwrap();
        assert_eq!(rep.instances_left_unexpanded, 0);
        let inst = doc.nodes.values().find(|n| n.name == "HugeInst").unwrap();
        assert_eq!(inst.children.len(), PER_INSTANCE_CLONE_BUDGET);
    }

    #[test]
    fn max_id_overflow_is_an_error_in_import() {
        let mut cx = Ctx {
            doc: Document::new("overflow"),
            blobs: &[],
            fast_derived_map: None,
            large_file: false,
            ids: BTreeMap::new(),
            instances: Vec::new(),
            unresolved: Vec::new(),
            component_keys: BTreeMap::new(),
            overrides: BTreeMap::new(),
            next_clone: 0,
            clone_budget_total: MAX_IMPORT_CLONES,
            cloned_nodes: 0,
            budget_exhausted: false,
            unexpanded_instances: BTreeSet::new(),
            override_keys: HashMap::new(),
            col_anchor_guids: HashMap::new(),
            row_anchor_guids: HashMap::new(),
            grid_col_track_ids: HashMap::new(),
            grid_row_track_ids: HashMap::new(),
            no_auto_layout: HashSet::new(),
            text_run_sids: HashMap::new(),
            copy_run_sids: HashMap::new(),
            copy_layer_decoration: HashMap::new(),
            text_wires: HashMap::new(),
            nested_texts: HashMap::new(),
            scales: BTreeMap::new(),
            library_keys: BTreeMap::new(),
            pending_swaps: Vec::new(),
            rest_overrides: Vec::new(),
            node_lock_fields: HashSet::new(),
            proto: Vec::new(),
            overlay_props: BTreeMap::new(),
            flow_pages: Vec::new(),
            path_cache: HashMap::new(),
            blob_cache: HashMap::new(),
            expanded_comps: HashSet::new(),
            text_style_ids: Default::default(),
            has_instance_swap_values: false,
            has_connectors: false,
            keep_unknown_keys: true,
            connectors: Vec::new(),
            deferred_pending: None,
            loader_writes: None,
        };
        cx.doc.nodes.insert(NodeId(u64::MAX), Node::new(NodeId(u64::MAX), NodeKind::Rectangle));
        let err = cx.finish(true).unwrap_err();
        assert!(err.to_string().contains("node id space exhausted"), "{err}");
    }

    #[test]
    fn fresh_id_is_checked() {
        let mut cx = Ctx {
            doc: Document::new("fresh"),
            blobs: &[],
            fast_derived_map: None,
            large_file: false,
            ids: BTreeMap::new(),
            instances: Vec::new(),
            unresolved: Vec::new(),
            component_keys: BTreeMap::new(),
            overrides: BTreeMap::new(),
            next_clone: 0,
            clone_budget_total: MAX_IMPORT_CLONES,
            cloned_nodes: 0,
            budget_exhausted: false,
            unexpanded_instances: BTreeSet::new(),
            override_keys: HashMap::new(),
            col_anchor_guids: HashMap::new(),
            row_anchor_guids: HashMap::new(),
            grid_col_track_ids: HashMap::new(),
            grid_row_track_ids: HashMap::new(),
            no_auto_layout: HashSet::new(),
            text_run_sids: HashMap::new(),
            copy_run_sids: HashMap::new(),
            copy_layer_decoration: HashMap::new(),
            text_wires: HashMap::new(),
            nested_texts: HashMap::new(),
            scales: BTreeMap::new(),
            library_keys: BTreeMap::new(),
            pending_swaps: Vec::new(),
            rest_overrides: Vec::new(),
            node_lock_fields: HashSet::new(),
            proto: Vec::new(),
            overlay_props: BTreeMap::new(),
            flow_pages: Vec::new(),
            path_cache: HashMap::new(),
            blob_cache: HashMap::new(),
            expanded_comps: HashSet::new(),
            text_style_ids: Default::default(),
            has_instance_swap_values: false,
            has_connectors: false,
            keep_unknown_keys: true,
            connectors: Vec::new(),
            deferred_pending: None,
            loader_writes: None,
        };
        // Edge case 4: highest id is u64::MAX - 1 -> first clone id (u64::MAX) works, second reports exhaustion.
        let page = cx.doc.add_page("P");
        let comp_id = NodeId(10);
        let mut comp = Node::new(comp_id, NodeKind::Component(FrameProps::default()));
        let child_id = NodeId(11);
        let mut child = Node::new(child_id, NodeKind::Rectangle);
        child.parent = Some(comp_id);
        comp.children.push(child_id);
        comp.parent = Some(page);
        let inst1 = NodeId(12);
        let mut i1 = Node::new(inst1, NodeKind::Instance { frame: FrameProps::default(), component: None, component_key: None });
        i1.parent = Some(page);
        let inst2 = NodeId(u64::MAX - 2);
        let mut i2 = Node::new(inst2, NodeKind::Instance { frame: FrameProps::default(), component: None, component_key: None });
        i2.parent = Some(page);
        cx.doc.get_mut(page).unwrap().children.extend([comp_id, inst1, inst2]);
        cx.doc.nodes.insert(comp_id, comp);
        cx.doc.nodes.insert(child_id, child);
        cx.doc.nodes.insert(inst1, i1);
        cx.doc.nodes.insert(inst2, i2);
        cx.ids.insert("10:1".into(), comp_id);
        cx.instances.push((inst1, "10:1".into()));
        cx.instances.push((inst2, "10:1".into()));
        let err = cx.finish(true).unwrap_err();
        assert!(err.to_string().contains("node id space exhausted"), "{err}");
        // First instance got u64::MAX - 1; second instance overflowed when advancing past u64::MAX.
        assert_eq!(cx.doc.get(inst1).unwrap().children, vec![NodeId(u64::MAX - 1)]);
    }

    #[test]
    fn nan_round_trip_import_save_reopen() {
        let mut doc = import_rest_value(&component_chain(4), true).unwrap();
        let rect_id = doc.nodes.values().find(|n| matches!(n.kind, NodeKind::Rectangle) && n.component.source.is_none()).unwrap().id;
        doc.get_mut(rect_id).unwrap().size.x = f32::NAN;
        doc.get_mut(rect_id).unwrap().transform.tx = f32::INFINITY;

        let (native_json, replaced) = doc.to_json_counted().unwrap();
        assert!(replaced >= 2, "expected non-finite numbers to be replaced on save, got {replaced}");
        assert_eq!(doc.to_json().unwrap(), native_json);
        let (reopened_native, native_report) = Document::from_json_with_report(&native_json).unwrap();
        assert!(native_report.is_clean());
        assert_eq!(reopened_native.get(rect_id).unwrap().size.x, 0.0);
        assert_eq!(reopened_native.get(rect_id).unwrap().transform.tx, 0.0);

        let legacy_json = serde_json::to_string(&doc).unwrap();
        let (reopened_legacy, legacy_report) = Document::from_json_with_report(&legacy_json).unwrap();
        assert!(legacy_report.non_finite_numbers > 0);
        assert_eq!(reopened_legacy.get(rect_id).unwrap().size.x, 0.0);
        assert_eq!(reopened_legacy.get(rect_id).unwrap().transform.tx, 0.0);

        let bytes = crate::export_fig(&doc).unwrap();
        let fig_imported = crate::import_fig(&bytes).unwrap();
        for n in fig_imported.nodes.values() {
            assert!(n.size.x.is_finite() && n.size.y.is_finite());
            assert!(n.transform.tx.is_finite() && n.transform.ty.is_finite());
        }
        let fig_rect = fig_imported.nodes.values().find(|n| matches!(n.kind, NodeKind::Rectangle) && n.component.source.is_none()).unwrap();
        assert_eq!(fig_rect.size.x, 0.0);
        assert_eq!(fig_rect.transform.tx, 0.0);
    }
}

#[cfg(test)]
mod grid_sizing_tests {
    use super::*;

    #[test]
    fn plain_and_repeat_tracks_keep_their_meaning() {
        let (n, t) = parse_grid_sizing("1fr 2fr 120px auto");
        assert_eq!(n, 4);
        assert_eq!(t[..4], [GridTrack::Flex(1.0), GridTrack::Flex(2.0), GridTrack::Fixed(120.0), GridTrack::Hug]);
        let (n, t) = parse_grid_sizing("REPEAT(3, 1fr 50px) auto");
        assert_eq!(n, 7);
        assert_eq!(
            t[..7],
            [
                GridTrack::Flex(1.0),
                GridTrack::Fixed(50.0),
                GridTrack::Flex(1.0),
                GridTrack::Fixed(50.0),
                GridTrack::Flex(1.0),
                GridTrack::Fixed(50.0),
                GridTrack::Hug
            ]
        );
        assert_eq!(parse_grid_sizing("minmax(0, 1fr)").0, 1);
    }

    #[test]
    fn nested_repeat_bomb_is_counted_not_expanded() {
        // 64^6 tracks if expanded.
        let s = format!("{}1fr{}", "repeat(64, ".repeat(6), ")".repeat(6));
        let (n, t) = parse_grid_sizing(&s);
        assert_eq!(n, 1024);
        assert!(t.iter().all(|x| *x == GridTrack::Flex(1.0)));
    }

    #[test]
    fn deeply_nested_repeat_stops_at_depth_cap() {
        let s = format!("{}1fr{}", "repeat(2, ".repeat(20_000), ")".repeat(20_000));
        let (n, _) = parse_grid_sizing(&s);
        assert!(n <= 1024);
    }

    #[test]
    fn long_track_list_parses_in_linear_time() {
        let s = "1fr ".repeat(200_000);
        let started = std::time::Instant::now();
        let (n, _) = parse_grid_sizing(&s);
        assert_eq!(n, 1024);
        assert!(started.elapsed().as_millis() < 900, "took {:?}", started.elapsed());
        let unclosed = "repeat( ".repeat(100_000);
        let started = std::time::Instant::now();
        let _ = parse_grid_sizing(&unclosed);
        assert!(started.elapsed().as_millis() < 900, "took {:?}", started.elapsed());
    }

    #[test]
    fn unclosed_minmax_stops_the_scan_in_linear_time() {
        // Everything after an unclosed minmax( has no defined extent, like an unclosed repeat(.
        let (n, t) = parse_grid_sizing("1fr 50px minmax( 2fr 3fr");
        assert_eq!(n, 2);
        assert_eq!(t[..2], [GridTrack::Flex(1.0), GridTrack::Fixed(50.0)]);
        // 80k such tokens rescanned the tail each time (846 ms measured quadratic); linear parsing takes a few ms.
        let s = "minmax( ".repeat(80_000);
        let started = std::time::Instant::now();
        let (n, _) = parse_grid_sizing(&s);
        assert_eq!(n, 0);
        assert!(started.elapsed().as_millis() < 250, "took {:?}", started.elapsed());
    }

    #[test]
    fn non_finite_track_tokens_fall_back_to_finite_defaults() {
        let (n, t) = parse_grid_sizing("NaNfr inffr -inffr NaNpx infpx -infpx inf -inf");
        assert_eq!(n, 8);
        assert_eq!(
            t,
            [
                GridTrack::Flex(1.0),
                GridTrack::Flex(1.0),
                GridTrack::Flex(1.0),
                GridTrack::Fixed(0.0),
                GridTrack::Fixed(0.0),
                GridTrack::Fixed(0.0),
                GridTrack::Flex(1.0),
                GridTrack::Flex(1.0),
            ]
        );
    }
}

#[cfg(test)]
mod keep_unknown_keys_tests {
    use super::*;
    use serde_json::json;

    fn payload() -> Value {
        let item = |ty: &str| json!({"id": format!("1:{ty}"), "name": ty, "type": ty, "size": {"x": 10.0, "y": 10.0}, "relativeTransform": [[1, 0, 0], [0, 1, 0]], "futureKey": 1});
        json!({"name": "x", "document": {"id": "0:0", "name": "Document", "type": "DOCUMENT", "children": [
            {"id": "0:1", "name": "Page", "type": "CANVAS", "children": [item("RECTANGLE"), item("STICKY"), item("SHAPE_WITH_TEXT"), item("STAMP"), item("SECTION")]}]}})
    }

    fn kept(doc: &Document) -> usize {
        doc.nodes
            .values()
            .map(|n| {
                n.extra.len()
                    + match &n.kind {
                        NodeKind::Sticky(s) => s.extra.len(),
                        NodeKind::ShapeWithText(s) => s.extra.len(),
                        NodeKind::Connector(c) => c.extra.len(),
                        _ => 0,
                    }
            })
            .sum()
    }

    #[test]
    fn the_option_decides_whether_unknown_keys_are_kept() {
        let (doc, _) = import_rest_value_with_blobs_and_budget(&payload(), true, &[], None, CLONE_BUDGET_TOTAL, true).unwrap();
        assert_eq!(kept(&doc), 5, "every kind keeps its futureKey");
        let (doc, _) = import_rest_value_with_blobs_and_budget(&payload(), true, &[], None, CLONE_BUDGET_TOTAL, false).unwrap();
        assert_eq!(kept(&doc), 0);
    }

    #[test]
    fn an_import_from_binary_records_keeps_no_unknown_keys() {
        let (doc, _) =
            import_rest_value_owned_with_budget(payload(), true, &[], None, Default::default(), CLONE_BUDGET_TOTAL, KEEP_UNKNOWN_KEYS_FROM_BINARY).unwrap();
        assert_eq!(kept(&doc), 0, "the .fig, node-change and clipboard imports pass this value");
    }
}
