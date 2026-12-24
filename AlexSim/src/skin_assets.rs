use crate::sim::SkinEntryDto;
use reborn_ui::skin::{relative_name, MANIFEST, MANIFEST_MAX};
use reborn_ui::theme::color as dark_color;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

const PALETTE_TOKENS: [&str; 12] = [
    "bg", "text", "muted", "dim", "accent", "glass", "scrim", "sheet", "track", "danger",
    "success", "warning",
];

const SPECIAL_IMAGE_ROLES: [&str; 3] = ["no_cover", "play_all", "shuffle_all"];

#[derive(Debug, Clone, Serialize)]
pub struct SkinAtlasInfoDto {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct SkinAssetsSummaryDto {
    pub images: usize,
    pub missing_images: usize,
    pub unreferenced_images: usize,
    pub icons: usize,
    pub palette_defined: usize,
    pub colors: usize,
    pub fonts: usize,
    pub missing_fonts: usize,
    pub parts: usize,
    pub screens: usize,
    pub other_files: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct SkinColorDto {
    pub key: String,
    pub value: Option<String>,
    pub resolved: String,
    pub is_default: bool,
    pub is_dynamic_accent: bool,
    pub contrast_on_bg: Option<f32>,
    pub used_in: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImageUsageDto {
    pub location: String,
    pub kind: String,
    pub w: Option<f32>,
    pub h: Option<f32>,
    pub slice: Option<[u16; 4]>,
    pub tint: Option<String>,
    pub fill_mode: Option<String>,
    pub frames: Option<u16>,
    pub fps: Option<f32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SkinImageDto {
    pub key: Option<String>,
    pub path: String,
    pub exists: bool,
    pub size_bytes: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub format: String,
    pub special_role: Option<String>,
    pub icon_slots: Vec<String>,
    pub unreferenced: bool,
    pub usages: Vec<ImageUsageDto>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SkinIconOverrideDto {
    pub icon: String,
    pub image_key: String,
    pub image_path: Option<String>,
    pub exists: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SkinFontDto {
    pub key: Option<String>,
    pub file: String,
    pub size: Option<f32>,
    pub charset: Option<String>,
    pub exists: bool,
    pub size_bytes: u64,
    pub unreferenced: bool,
    pub used_in: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SkinLayoutSummaryDto {
    pub name: String,
    pub element_count: usize,
    pub images: Vec<String>,
    pub fonts: Vec<String>,
    pub colors: Vec<String>,
    pub parts_used: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SkinOtherFileDto {
    pub path: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SkinAssetsDto {
    pub id: String,
    pub name: String,
    pub author: String,
    pub version: String,
    pub description: String,
    pub dir: String,
    pub format: Option<u32>,
    pub cover_shape: String,
    pub is_builtin: bool,
    pub is_active: bool,
    pub problem: Option<String>,
    pub warnings: Vec<String>,
    pub atlas: Option<SkinAtlasInfoDto>,
    pub summary: SkinAssetsSummaryDto,
    pub palette: Vec<SkinColorDto>,
    pub colors: Vec<SkinColorDto>,
    pub images: Vec<SkinImageDto>,
    pub icons: Vec<SkinIconOverrideDto>,
    pub fonts: Vec<SkinFontDto>,
    pub parts: Vec<SkinLayoutSummaryDto>,
    pub screens: Vec<SkinLayoutSummaryDto>,
    pub other_files: Vec<SkinOtherFileDto>,
}

#[derive(Default)]
struct UsageIndex {
    image_usages: BTreeMap<String, Vec<ImageUsageDto>>,
    font_usages: BTreeMap<String, BTreeSet<String>>,
    color_usages: BTreeMap<String, BTreeSet<String>>,
}

#[derive(Default)]
struct LayoutStats {
    element_count: usize,
    images: BTreeSet<String>,
    fonts: BTreeSet<String>,
    colors: BTreeSet<String>,
    parts_used: BTreeSet<String>,
}

pub fn inspect_builtin_skin(id: &str, is_active: bool) -> SkinAssetsDto {
    let is_light = id == "reborn-light";
    let (norm_id, name, desc, bg_u32, defaults): (&str, &str, &str, u32, [(&str, u32); 12]) =
        if is_light {
            (
                "reborn-light",
                "Reborn Light",
                "Built-in firmware light appearance (recolored from Reborn Dark).",
                0xF3F4_F6FF,
                [
                    ("bg", 0xF3F4_F6FF),
                    ("text", 0x1517_1CFF),
                    ("muted", 0x5055_5FFF),
                    ("dim", 0x6469_76FF),
                    ("accent", 0x2563_D9FF),
                    ("glass", 0x0000_0024),
                    ("scrim", 0x0000_0066),
                    ("sheet", 0xFFFF_FFFF),
                    ("track", 0xD5D8_DEFF),
                    ("danger", 0xC832_1EFF),
                    ("success", 0x1C80_48FF),
                    ("warning", 0x9A64_00FF),
                ],
            )
        } else {
            (
                "reborn-dark",
                "Reborn Dark",
                "Built-in firmware dark appearance.",
                dark_color::BG,
                [
                    ("bg", dark_color::BG),
                    ("text", dark_color::TEXT),
                    ("muted", dark_color::MUTED),
                    ("dim", dark_color::DIM),
                    ("accent", dark_color::ACCENT),
                    ("glass", 0xFFFF_FFFF),
                    ("scrim", dark_color::BLACK),
                    ("sheet", dark_color::SHEET | 0xFF),
                    ("track", dark_color::RING_TRACK),
                    ("danger", dark_color::DANGER),
                    ("success", dark_color::SUCCESS),
                    ("warning", dark_color::WARNING),
                ],
            )
        };

    let palette: Vec<SkinColorDto> = defaults
        .into_iter()
        .map(|(k, rgba)| {
            let hex = format_hex(rgba);
            let contrast = if k == "bg" {
                None
            } else {
                Some(round2(contrast_ratio(rgba, bg_u32)))
            };
            SkinColorDto {
                key: k.to_owned(),
                value: Some(hex.clone()),
                resolved: hex,
                is_default: true,
                is_dynamic_accent: k == "accent",
                contrast_on_bg: contrast,
                used_in: Vec::new(),
            }
        })
        .collect();

    SkinAssetsDto {
        id: norm_id.to_owned(),
        name: name.to_owned(),
        author: "Y2Reborn".to_owned(),
        version: "Built-in".to_owned(),
        description: desc.to_owned(),
        dir: String::new(),
        format: None,
        cover_shape: "rounded".to_owned(),
        is_builtin: true,
        is_active,
        problem: None,
        warnings: Vec::new(),
        atlas: None,
        summary: SkinAssetsSummaryDto {
            images: 0,
            missing_images: 0,
            unreferenced_images: 0,
            icons: 0,
            palette_defined: palette.len(),
            colors: 0,
            fonts: 0,
            missing_fonts: 0,
            parts: 0,
            screens: 0,
            other_files: 0,
        },
        palette,
        colors: Vec::new(),
        images: Vec::new(),
        icons: Vec::new(),
        fonts: Vec::new(),
        parts: Vec::new(),
        screens: Vec::new(),
        other_files: Vec::new(),
    }
}

pub fn inspect_skin(
    entry: &SkinEntryDto,
    is_active: bool,
    active_warnings: Vec<String>,
    active_atlas: Option<(u32, u32)>,
) -> SkinAssetsDto {
    let dir = Path::new(&entry.dir);
    let mut problem = entry.problem.clone();

    let manifest_val = match read_manifest_json(dir) {
        Ok(v) => Some(v),
        Err(e) => {
            if problem.is_none() {
                problem = Some(e);
            }
            None
        }
    };

    let root_obj = manifest_val.as_ref().and_then(Value::as_object);

    let name = str_field(root_obj, "name").unwrap_or_else(|| entry.name.clone());
    let author = str_field(root_obj, "author").unwrap_or_else(|| entry.author.clone());
    let version = str_field(root_obj, "version").unwrap_or_else(|| entry.version.clone());
    let description =
        str_field(root_obj, "description").unwrap_or_else(|| entry.description.clone());
    let format = root_obj
        .and_then(|o| o.get("format"))
        .and_then(Value::as_u64)
        .map(|n| n as u32);
    let cover_shape = str_field(root_obj, "cover_shape").unwrap_or_else(|| "rounded".to_owned());

    // Collect disk files first (normalized forward-slash paths -> file size).
    let mut disk_files: BTreeMap<String, u64> = BTreeMap::new();
    if dir.is_dir() {
        walk_skin_files(dir, dir, &mut disk_files);
    }

    // Walk parts & screens to build layout summaries and usage maps.
    let mut usage_idx = UsageIndex::default();
    let parts = collect_layouts(root_obj, "parts", "part", &mut usage_idx);
    let screens = collect_layouts(root_obj, "screens", "screen", &mut usage_idx);

    // Palette & custom colors
    let palette_obj = root_obj.and_then(|o| o.get("palette")).and_then(Value::as_object);
    let bg_rgba = palette_obj
        .and_then(|p| p.get("bg"))
        .and_then(Value::as_str)
        .and_then(parse_hex)
        .unwrap_or(dark_color::BG);

    let mut palette_defined = 0usize;
    let palette: Vec<SkinColorDto> = PALETTE_TOKENS
        .into_iter()
        .map(|tok| {
            let raw_val = palette_obj
                .and_then(|p| p.get(tok))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let is_default = raw_val.is_none();
            if !is_default {
                palette_defined += 1;
            }
            let is_dynamic_accent = tok == "accent" && is_default;
            let default_rgba = default_palette_rgba(tok);
            let resolved_rgba = raw_val
                .as_deref()
                .and_then(parse_hex)
                .unwrap_or(default_rgba);
            let resolved = format_hex(resolved_rgba);
            let contrast_on_bg = if tok == "bg" {
                None
            } else {
                Some(round2(contrast_ratio(resolved_rgba, bg_rgba)))
            };
            let used_in = usage_idx
                .color_usages
                .get(tok)
                .map(|s| s.iter().cloned().collect())
                .unwrap_or_default();
            SkinColorDto {
                key: tok.to_owned(),
                value: raw_val,
                resolved,
                is_default,
                is_dynamic_accent,
                contrast_on_bg,
                used_in,
            }
        })
        .collect();

    let colors_obj = root_obj.and_then(|o| o.get("colors")).and_then(Value::as_object);
    let mut colors = Vec::new();
    if let Some(map) = colors_obj {
        for (key, val) in map {
            let raw_val = val.as_str().map(str::to_owned);
            let parsed = raw_val.as_deref().and_then(parse_hex);
            let resolved = parsed
                .map(format_hex)
                .unwrap_or_else(|| raw_val.clone().unwrap_or_default());
            let contrast_on_bg = parsed.map(|c| round2(contrast_ratio(c, bg_rgba)));
            let used_in = usage_idx
                .color_usages
                .get(key)
                .map(|s| s.iter().cloned().collect())
                .unwrap_or_default();
            colors.push(SkinColorDto {
                key: key.clone(),
                value: raw_val,
                resolved,
                is_default: false,
                is_dynamic_accent: false,
                contrast_on_bg,
                used_in,
            });
        }
    }

    // Icons map (icon_slot -> image_key) and reverse index (image_key -> Vec<icon_slot>)
    let icons_obj = root_obj.and_then(|o| o.get("icons")).and_then(Value::as_object);
    let images_obj = root_obj.and_then(|o| o.get("images")).and_then(Value::as_object);
    let mut icon_slots_by_img: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut icons = Vec::new();
    if let Some(map) = icons_obj {
        for (icon_name, val) in map {
            let image_key = val.as_str().unwrap_or("").to_owned();
            let image_path = images_obj
                .and_then(|imgs| imgs.get(&image_key))
                .and_then(Value::as_str)
                .map(normalize_rel_path);
            let exists = image_path
                .as_deref()
                .is_some_and(|p| check_inside_file(dir, p).is_some());
            icon_slots_by_img
                .entry(image_key.clone())
                .or_default()
                .push(icon_name.clone());
            icons.push(SkinIconOverrideDto {
                icon: icon_name.clone(),
                image_key,
                image_path,
                exists,
            });
        }
    }

    // Images declared in manifest + unreferenced image files on disk
    let mut images = Vec::new();
    let mut referenced_files: BTreeSet<String> = BTreeSet::new();
    let mut missing_images = 0usize;

    if let Some(map) = images_obj {
        for (key, val) in map {
            let rel = normalize_rel_path(val.as_str().unwrap_or(""));
            if !rel.is_empty() {
                referenced_files.insert(rel.clone());
            }
            let valid_path = check_inside_file(dir, &rel);
            let (exists, size_bytes, dims) = match valid_path {
                Some(ref full) => {
                    let size = fs::metadata(full).map(|m| m.len()).unwrap_or(0);
                    let dims = probe_image_dimensions(full);
                    (true, size, dims)
                }
                None => (false, 0, None),
            };
            if !exists {
                missing_images += 1;
            }
            let special_role = SPECIAL_IMAGE_ROLES
                .contains(&key.as_str())
                .then(|| key.clone());
            let icon_slots = icon_slots_by_img.get(key).cloned().unwrap_or_default();
            let usages = usage_idx.image_usages.get(key).cloned().unwrap_or_default();
            let unreferenced = usages.is_empty() && icon_slots.is_empty() && special_role.is_none();

            images.push(SkinImageDto {
                key: Some(key.clone()),
                format: image_format_label(&rel),
                path: rel,
                exists,
                size_bytes,
                width: dims.map(|d| d.0),
                height: dims.map(|d| d.1),
                special_role,
                icon_slots,
                unreferenced,
                usages,
            });
        }
    }

    // Fonts declared in manifest
    let fonts_obj = root_obj.and_then(|o| o.get("fonts")).and_then(Value::as_object);
    let mut fonts = Vec::new();
    let mut missing_fonts = 0usize;
    if let Some(map) = fonts_obj {
        for (key, val) in map {
            let rel = normalize_rel_path(
                val.as_object()
                    .and_then(|o| o.get("file"))
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            );
            if !rel.is_empty() {
                referenced_files.insert(rel.clone());
            }
            let size = val
                .as_object()
                .and_then(|o| o.get("size"))
                .and_then(Value::as_f64)
                .map(|n| n as f32);
            let charset = val
                .as_object()
                .and_then(|o| o.get("charset"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let (exists, size_bytes) = match check_inside_file(dir, &rel) {
                Some(ref full) => (true, fs::metadata(full).map(|m| m.len()).unwrap_or(0)),
                None => (false, 0),
            };
            if !exists {
                missing_fonts += 1;
            }
            let used_in: Vec<String> = usage_idx
                .font_usages
                .get(key)
                .map(|s| s.iter().cloned().collect())
                .unwrap_or_default();
            let unreferenced = used_in.is_empty();
            fonts.push(SkinFontDto {
                key: Some(key.clone()),
                file: rel,
                size,
                charset,
                exists,
                size_bytes,
                unreferenced,
                used_in,
            });
        }
    }

    // Extra files on disk not referenced by manifest images or fonts
    let mut other_files = Vec::new();
    for (rel, size_bytes) in &disk_files {
        if referenced_files.contains(rel) {
            continue;
        }
        if is_image_ext(rel) {
            let dims = check_inside_file(dir, rel).and_then(|p| probe_image_dimensions(&p));
            images.push(SkinImageDto {
                key: None,
                format: image_format_label(rel),
                path: rel.clone(),
                exists: true,
                size_bytes: *size_bytes,
                width: dims.map(|d| d.0),
                height: dims.map(|d| d.1),
                special_role: None,
                icon_slots: Vec::new(),
                unreferenced: true,
                usages: Vec::new(),
            });
        } else if is_font_ext(rel) {
            fonts.push(SkinFontDto {
                key: None,
                file: rel.clone(),
                size: None,
                charset: None,
                exists: true,
                size_bytes: *size_bytes,
                unreferenced: true,
                used_in: Vec::new(),
            });
        } else {
            other_files.push(SkinOtherFileDto {
                path: rel.clone(),
                size_bytes: *size_bytes,
            });
        }
    }

    let unreferenced_images = images.iter().filter(|i| i.unreferenced).count();
    let atlas = active_atlas
        .filter(|(w, h)| *w > 0 && *h > 0)
        .map(|(width, height)| SkinAtlasInfoDto { width, height });

    let summary = SkinAssetsSummaryDto {
        images: images.len(),
        missing_images,
        unreferenced_images,
        icons: icons.len(),
        palette_defined,
        colors: colors.len(),
        fonts: fonts.len(),
        missing_fonts,
        parts: parts.len(),
        screens: screens.len(),
        other_files: other_files.len(),
    };

    SkinAssetsDto {
        id: entry.id.clone(),
        name,
        author,
        version,
        description,
        dir: entry.dir.clone(),
        format,
        cover_shape,
        is_builtin: false,
        is_active,
        problem,
        warnings: active_warnings,
        atlas,
        summary,
        palette,
        colors,
        images,
        icons,
        fonts,
        parts,
        screens,
        other_files,
    }
}

pub fn resolve_skin_file(skin_dir: &Path, rel_path: &str) -> Result<(PathBuf, &'static str), String> {
    if !relative_name(rel_path) {
        return Err("Invalid relative path inside skin folder".into());
    }
    let canon_root = skin_dir
        .canonicalize()
        .map_err(|_| "Skin folder cannot be read".to_owned())?;
    let real = canon_root
        .join(rel_path)
        .canonicalize()
        .map_err(|_| "File not found".to_owned())?;
    if !real.starts_with(&canon_root) || !real.is_file() {
        return Err("Path escapes skin folder or is not a file".into());
    }
    Ok((real, mime_type_for(rel_path)))
}

fn read_manifest_json(dir: &Path) -> Result<Value, String> {
    let file = fs::File::open(dir.join(MANIFEST)).map_err(|e| format!("{MANIFEST}: {e}"))?;
    let meta = file.metadata().map_err(|e| format!("{MANIFEST}: {e}"))?;
    if !meta.is_file() {
        return Err(format!("{MANIFEST} is not a file"));
    }
    if meta.len() > MANIFEST_MAX {
        return Err(format!("{MANIFEST} is larger than {} KB", MANIFEST_MAX / 1024));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MANIFEST_MAX + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("{MANIFEST}: {e}"))?;
    if bytes.len() as u64 > MANIFEST_MAX {
        return Err(format!("{MANIFEST} is larger than {} KB", MANIFEST_MAX / 1024));
    }
    serde_json::from_slice::<Value>(&bytes).map_err(|e| format!("{MANIFEST}: {e}"))
}

fn collect_layouts(
    root_obj: Option<&serde_json::Map<String, Value>>,
    section_key: &str,
    prefix: &str,
    usage_idx: &mut UsageIndex,
) -> Vec<SkinLayoutSummaryDto> {
    let Some(map) = root_obj
        .and_then(|o| o.get(section_key))
        .and_then(Value::as_object)
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (name, val) in map {
        let mut stats = LayoutStats::default();
        let location = format!("{prefix}:{name}");
        if let Some(arr) = val.as_array() {
            for el in arr {
                visit_element(el, &location, &mut stats, usage_idx);
            }
        }
        out.push(SkinLayoutSummaryDto {
            name: name.clone(),
            element_count: stats.element_count,
            images: stats.images.into_iter().collect(),
            fonts: stats.fonts.into_iter().collect(),
            colors: stats.colors.into_iter().collect(),
            parts_used: stats.parts_used.into_iter().collect(),
        });
    }
    out
}

fn visit_element(el: &Value, location: &str, stats: &mut LayoutStats, usage_idx: &mut UsageIndex) {
    let Some(obj) = el.as_object() else {
        return;
    };
    stats.element_count += 1;

    let kind = obj.get("type").and_then(Value::as_str).unwrap_or("");
    let w = obj.get("w").and_then(Value::as_f64).map(|n| n as f32);
    let h = obj.get("h").and_then(Value::as_f64).map(|n| n as f32);
    let slice = parse_slice(obj.get("slice"));
    let tint = obj.get("tint").and_then(Value::as_str).map(str::to_owned);
    let fill_mode = obj
        .get("fill_mode")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let frames = obj
        .get("frames")
        .and_then(Value::as_f64)
        .filter(|&n| n >= 1.0 && n <= u16::MAX as f64)
        .map(|n| n as u16);
    let fps = obj.get("fps").and_then(Value::as_f64).map(|n| n as f32);

    if let Some(img) = obj.get("image").and_then(Value::as_str) {
        stats.images.insert(img.to_owned());
        usage_idx
            .image_usages
            .entry(img.to_owned())
            .or_default()
            .push(ImageUsageDto {
                location: location.to_owned(),
                kind: "image".to_owned(),
                w,
                h,
                slice,
                tint: tint.clone(),
                fill_mode: None,
                frames,
                fps,
            });
    }
    if let Some(img) = obj.get("fill_image").and_then(Value::as_str) {
        stats.images.insert(img.to_owned());
        usage_idx
            .image_usages
            .entry(img.to_owned())
            .or_default()
            .push(ImageUsageDto {
                location: location.to_owned(),
                kind: "bar.fill_image".to_owned(),
                w,
                h,
                slice,
                tint: None,
                fill_mode: fill_mode.clone(),
                frames: None,
                fps: None,
            });
    }
    if let Some(img) = obj.get("track_image").and_then(Value::as_str) {
        stats.images.insert(img.to_owned());
        usage_idx
            .image_usages
            .entry(img.to_owned())
            .or_default()
            .push(ImageUsageDto {
                location: location.to_owned(),
                kind: "bar.track_image".to_owned(),
                w,
                h,
                slice,
                tint: None,
                fill_mode: None,
                frames: None,
                fps: None,
            });
    }

    if let Some(font) = obj.get("font").and_then(Value::as_str) {
        stats.fonts.insert(font.to_owned());
        usage_idx
            .font_usages
            .entry(font.to_owned())
            .or_default()
            .insert(location.to_owned());
    }

    for field in [
        "color", "dim", "charge", "top", "bottom", "tint", "track", "fill", "knob",
    ] {
        if let Some(raw) = obj.get(field).and_then(Value::as_str) {
            record_color_ref(raw, location, stats, usage_idx);
        }
    }
    if let Some(sb) = obj.get("scrollbar").and_then(Value::as_object) {
        for field in ["track", "thumb"] {
            if let Some(raw) = sb.get(field).and_then(Value::as_str) {
                record_color_ref(raw, location, stats, usage_idx);
            }
        }
    }

    if kind == "part" {
        if let Some(part_name) = obj.get("name").and_then(Value::as_str) {
            stats.parts_used.insert(part_name.to_owned());
        }
    }

    for nested_key in ["elements", "row", "focused"] {
        if let Some(arr) = obj.get(nested_key).and_then(Value::as_array) {
            for child in arr {
                visit_element(child, location, stats, usage_idx);
            }
        }
    }
}

fn record_color_ref(raw: &str, location: &str, stats: &mut LayoutStats, usage_idx: &mut UsageIndex) {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return;
    }
    let name = trimmed.split('/').next().unwrap_or(trimmed).trim();
    if name.is_empty() || name.starts_with('#') {
        return;
    }
    stats.colors.insert(name.to_owned());
    usage_idx
        .color_usages
        .entry(name.to_owned())
        .or_default()
        .insert(location.to_owned());
}

fn parse_slice(val: Option<&Value>) -> Option<[u16; 4]> {
    let arr = val?.as_array()?;
    if arr.len() != 4 {
        return None;
    }
    Some([
        arr[0].as_u64()? as u16,
        arr[1].as_u64()? as u16,
        arr[2].as_u64()? as u16,
        arr[3].as_u64()? as u16,
    ])
}

fn walk_skin_files(root: &Path, dir: &Path, out: &mut BTreeMap<String, u64>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == ".git" || name_str == ".DS_Store" || name_str.starts_with("._") {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            walk_skin_files(root, &path, out);
        } else if meta.is_file() || meta.file_type().is_symlink() {
            let size = fs::metadata(&path).map(|m| m.len()).unwrap_or(meta.len());
            if let Ok(rel) = path.strip_prefix(root) {
                let rel_str = normalize_rel_path(&rel.to_string_lossy());
                out.insert(rel_str, size);
            }
        }
    }
}

fn check_inside_file(skin_dir: &Path, rel_path: &str) -> Option<PathBuf> {
    if !relative_name(rel_path) {
        return None;
    }
    let canon_root = skin_dir.canonicalize().ok()?;
    let real = canon_root.join(rel_path).canonicalize().ok()?;
    if real.starts_with(&canon_root) && real.is_file() {
        Some(real)
    } else {
        None
    }
}

fn normalize_rel_path(s: &str) -> String {
    s.trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .to_owned()
}

fn str_field(obj: Option<&serde_json::Map<String, Value>>, key: &str) -> Option<String> {
    obj?.get(key)?.as_str().map(str::to_owned)
}

fn ext_lower(path: &str) -> String {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default()
}

fn is_image_ext(path: &str) -> bool {
    matches!(
        ext_lower(path).as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg"
    )
}

fn is_font_ext(path: &str) -> bool {
    matches!(ext_lower(path).as_str(), "ttf" | "otf" | "woff" | "woff2")
}

fn image_format_label(path: &str) -> String {
    match ext_lower(path).as_str() {
        "png" => "PNG",
        "jpg" | "jpeg" => "JPEG",
        "webp" => "WebP",
        "gif" => "GIF",
        "svg" => "SVG",
        other if !other.is_empty() => return other.to_ascii_uppercase(),
        _ => "IMG",
    }
    .to_owned()
}

fn mime_type_for(path: &str) -> &'static str {
    match ext_lower(path).as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "json" => "application/json; charset=utf-8",
        "txt" | "md" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn default_palette_rgba(tok: &str) -> u32 {
    match tok {
        "bg" => dark_color::BG,
        "text" => dark_color::TEXT,
        "muted" => dark_color::MUTED,
        "dim" => dark_color::DIM,
        "accent" => dark_color::ACCENT,
        "glass" => 0xFFFF_FFFF,
        "scrim" => dark_color::BLACK,
        "sheet" => dark_color::SHEET | 0xFF,
        "track" => dark_color::RING_TRACK,
        "danger" => dark_color::DANGER,
        "success" => dark_color::SUCCESS,
        "warning" => dark_color::WARNING,
        _ => dark_color::TEXT,
    }
}

fn parse_hex(s: &str) -> Option<u32> {
    let h = s.trim().strip_prefix('#')?;
    if !h.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    match h.len() {
        6 => u32::from_str_radix(h, 16).ok().map(|v| (v << 8) | 0xFF),
        8 => u32::from_str_radix(h, 16).ok(),
        _ => None,
    }
}

fn format_hex(rgba: u32) -> String {
    let a = rgba & 0xFF;
    if a == 0xFF {
        format!("#{:06X}", rgba >> 8)
    } else {
        format!("#{rgba:08X}")
    }
}

fn luminance(c: u32) -> f32 {
    let ch = |shift: u32| {
        let v = ((c >> shift) & 0xFF) as f32 / 255.0;
        if v <= 0.039_28 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * ch(24) + 0.7152 * ch(16) + 0.0722 * ch(8)
}

fn contrast_ratio(a: u32, b: u32) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

fn round2(v: f32) -> f32 {
    (v * 100.0).round() / 100.0
}

fn probe_image_dimensions(path: &Path) -> Option<(u32, u32)> {
    let mut file = fs::File::open(path).ok()?;
    let mut buf = vec![0u8; 64 * 1024];
    let n = file.read(&mut buf).ok()?;
    buf.truncate(n);
    probe_image_bytes(&buf)
}

fn probe_image_bytes(b: &[u8]) -> Option<(u32, u32)> {
    // PNG: 8-byte sig + IHDR chunk (width at 16..20, height at 20..24)
    if b.len() >= 24 && b[..8] == [137, 80, 78, 71, 13, 10, 26, 10] && &b[12..16] == b"IHDR" {
        let w = u32::from_be_bytes([b[16], b[17], b[18], b[19]]);
        let h = u32::from_be_bytes([b[20], b[21], b[22], b[23]]);
        return (w > 0 && h > 0).then_some((w, h));
    }

    // GIF: GIF87a / GIF89a (little-endian u16 at 6..10)
    if b.len() >= 10 && (&b[..6] == b"GIF87a" || &b[..6] == b"GIF89a") {
        let w = u32::from(u16::from_le_bytes([b[6], b[7]]));
        let h = u32::from(u16::from_le_bytes([b[8], b[9]]));
        return (w > 0 && h > 0).then_some((w, h));
    }

    // WebP: RIFF....WEBP
    if b.len() >= 30 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        let chunk = &b[12..16];
        if chunk == b"VP8X" && b.len() >= 30 {
            let w = 1 + (u32::from(b[24]) | (u32::from(b[25]) << 8) | (u32::from(b[26]) << 16));
            let h = 1 + (u32::from(b[27]) | (u32::from(b[28]) << 8) | (u32::from(b[29]) << 16));
            return Some((w, h));
        }
        if chunk == b"VP8L" && b.len() >= 25 && b[20] == 0x2F {
            let bits = u32::from_le_bytes([b[21], b[22], b[23], b[24]]);
            let w = 1 + (bits & 0x3FFF);
            let h = 1 + ((bits >> 14) & 0x3FFF);
            return Some((w, h));
        }
        if chunk == b"VP8 " && b.len() >= 30 && b[23] == 0x9D && b[24] == 0x01 && b[25] == 0x2A {
            let w = u32::from(u16::from_le_bytes([b[26], b[27]]) & 0x3FFF);
            let h = u32::from(u16::from_le_bytes([b[28], b[29]]) & 0x3FFF);
            return (w > 0 && h > 0).then_some((w, h));
        }
    }

    // JPEG: SOI (FF D8), scan for SOF0/SOF1/SOF2
    if b.len() >= 4 && b[0] == 0xFF && b[1] == 0xD8 {
        let mut i = 2usize;
        while i + 9 < b.len() {
            if b[i] != 0xFF {
                i += 1;
                continue;
            }
            while i < b.len() && b[i] == 0xFF {
                i += 1;
            }
            if i >= b.len() {
                break;
            }
            let marker = b[i];
            i += 1;
            if marker == 0xD9 || marker == 0xDA {
                break;
            }
            if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
                continue;
            }
            if i + 2 > b.len() {
                break;
            }
            let seg_len = usize::from(u16::from_be_bytes([b[i], b[i + 1]]));
            if seg_len < 2 || i + seg_len > b.len() {
                break;
            }
            if matches!(marker, 0xC0 | 0xC1 | 0xC2) && seg_len >= 7 {
                let h = u32::from(u16::from_be_bytes([b[i + 3], b[i + 4]]));
                let w = u32::from(u16::from_be_bytes([b[i + 5], b[i + 6]]));
                return (w > 0 && h > 0).then_some((w, h));
            }
            i += seg_len;
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::SimState;

    #[test]
    fn inspects_real_repo_skins_accurately() {
        let sim = SimState::new();
        let dto = sim.state_dto();

        let vc = dto
            .skins
            .iter()
            .find(|s| s.id == "vice-city-night")
            .expect("vice-city-night skin present");
        let vc_assets = inspect_skin(vc, false, vec![], Some((512, 512)));
        assert_eq!(vc_assets.id, "vice-city-night");
        assert!(!vc_assets.is_builtin);
        assert_eq!(vc_assets.images.len(), 10);
        assert_eq!(vc_assets.summary.missing_images, 0);
        assert!(vc_assets.atlas.is_some());
        assert!(vc_assets
            .images
            .iter()
            .all(|i| i.exists && i.width.unwrap_or(0) > 0 && i.height.unwrap_or(0) > 0));
        let highlight = vc_assets
            .images
            .iter()
            .find(|i| i.key.as_deref() == Some("highlight"))
            .expect("highlight image");
        assert!(
            highlight.usages.iter().any(|u| u.slice.is_some()),
            "expected 9-slice usage on vice-city-night highlight"
        );
        assert_eq!(vc_assets.palette.len(), 12);
        assert!(vc_assets
            .palette
            .iter()
            .find(|c| c.key == "text")
            .and_then(|c| c.contrast_on_bg)
            .unwrap_or(0.0)
            > 4.5);

        let mb = dto
            .skins
            .iter()
            .find(|s| s.id == "mono-blue")
            .expect("mono-blue skin present");
        let mb_assets = inspect_skin(mb, false, vec![], None);
        assert_eq!(mb_assets.icons.len(), 4);
        assert!(mb_assets.icons.iter().all(|ic| ic.exists));
        let bar_text = mb_assets
            .colors
            .iter()
            .find(|c| c.key == "bar_text")
            .expect("bar_text color");
        assert!(
            !bar_text.used_in.is_empty(),
            "expected bar_text/45 usage to be attributed to bar_text"
        );

        let pq = dto
            .skins
            .iter()
            .find(|s| s.id == "pixel-quest")
            .expect("pixel-quest skin present");
        let pq_assets = inspect_skin(pq, false, vec![], None);
        assert_eq!(pq_assets.images.len(), 32);
        assert_eq!(pq_assets.summary.missing_images, 0);
        assert!(pq_assets.summary.fonts >= 7);
        assert!(pq_assets.summary.screens >= 10);
    }

    #[test]
    fn detects_unreferenced_and_missing_assets_and_blocks_traversal() {
        let root = std::env::temp_dir().join(format!("alexsim-skin-assets-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let skin_dir = root.join("sample");
        let imgs_dir = skin_dir.join("images");
        fs::create_dir_all(&imgs_dir).unwrap();
        fs::write(root.join("outside.png"), b"secret").unwrap();
        fs::write(imgs_dir.join("extra.png"), b"not-in-manifest").unwrap();
        std::os::unix::fs::symlink(root.join("outside.png"), imgs_dir.join("escape.png")).unwrap();
        fs::write(
            skin_dir.join(MANIFEST),
            r##"{
  "format": 1,
  "name": "Sample",
  "palette": { "bg": "#101010", "text": "#FFFFFF" },
  "images": { "missing_pic": "images/missing.png" },
  "screens": {
    "toast": [{ "type": "image", "x": 0, "y": 0, "w": 10, "h": 10, "image": "missing_pic" }]
  }
}"##,
        )
        .unwrap();

        let entry = SkinEntryDto {
            id: "sample".into(),
            name: "Sample".into(),
            author: String::new(),
            version: String::new(),
            description: String::new(),
            dir: skin_dir.display().to_string(),
            problem: None,
            swatch: vec![],
            is_custom: true,
        };
        let assets = inspect_skin(&entry, false, vec![], None);
        assert_eq!(assets.summary.missing_images, 1);
        assert!(assets
            .images
            .iter()
            .any(|i| i.key.as_deref() == Some("missing_pic") && !i.exists));
        assert!(assets
            .images
            .iter()
            .any(|i| i.key.is_none() && i.path == "images/extra.png" && i.unreferenced));

        // Safe file resolution
        assert!(resolve_skin_file(&skin_dir, "images/extra.png").is_ok());
        assert!(resolve_skin_file(&skin_dir, "../outside.png").is_err());
        assert!(resolve_skin_file(&skin_dir, "/etc/passwd").is_err());
        assert!(resolve_skin_file(&skin_dir, "images/escape.png").is_err());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn inspects_builtin_dark_and_light_themes() {
        let dark = inspect_builtin_skin("reborn-dark", true);
        assert!(dark.is_builtin);
        assert!(dark.is_active);
        assert_eq!(dark.palette.len(), 12);
        assert!(dark
            .palette
            .iter()
            .any(|c| c.key == "accent" && c.is_dynamic_accent));

        let light = inspect_builtin_skin("reborn-light", false);
        assert!(light.is_builtin);
        assert!(!light.is_active);
        assert_eq!(light.palette.len(), 12);
        assert_eq!(
            light.palette.iter().find(|c| c.key == "bg").unwrap().resolved,
            "#F3F4F6"
        );
    }
}
