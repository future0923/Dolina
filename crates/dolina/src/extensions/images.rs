use std::fs::{self, File};
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use image::ImageDecoder as _;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{Result, err};

pub(super) const SERVER: &str = "dolina-images";
const MARK: &str = "[Dolina image] ";
const MAX_FILES: usize = 4;
const MAX_FILE: u64 = 40 * 1024 * 1024;
const MAX_WIRE_BYTES: usize = 700 * 1024;
const MAX_ORIGINAL_BYTES: usize = 2900 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Origin {
    Read,
    Capture,
    Tool,
}

impl Origin {
    fn key(self) -> &'static str {
        match self { Self::Read => "read", Self::Capture => "capture", Self::Tool => "tool" }
    }

    pub(crate) fn label(self, count: usize) -> String {
        match self {
            Self::Read => format!("已查看 {count} 张图像"),
            Self::Capture => format!("已截取 {count} 张图像"),
            Self::Tool => format!("工具返回 {count} 张图像"),
        }
    }
}

pub(super) fn tools() -> Vec<Value> {
    vec![json!({
        "name":"view_image",
        "description":"Look at local images and get their actual content. Use for screenshots, reports, design files or any image file this machine can read: a project-relative path, an absolute path, or one starting with ~/. Not for images already attached to the user message. Default sends a resized copy; set detail to \"original\" when fine detail matters. No URLs.",
        "inputSchema":{"type":"object","additionalProperties":false,
            "properties":{"path":{"type":"string"},"paths":{"type":"array","minItems":1,"maxItems":MAX_FILES,"items":{"type":"string"}},
                "detail":{"type":"string","enum":["default","original"]}},
            "oneOf":[{"required":["path"]},{"required":["paths"]}]},
        "annotations":{"readOnlyHint":true,"destructiveHint":false}
    })]
}

pub(super) fn view(project: &Path, args: &Value) -> Result<Value> {
    let paths = match (args.get("path"), args.get("paths")) {
        (Some(path), None) => std::slice::from_ref(path),
        (None, Some(paths)) => paths.as_array().filter(|paths| (1..=MAX_FILES).contains(&paths.len()))
            .ok_or("paths 需要 1 至 4 个文件路径")?.as_slice(),
        _ => return Err("请提供 path 或 paths，不能同时提供".into()),
    };
    let original = match args.get("detail").and_then(Value::as_str) {
        None | Some("default") => false,
        Some("original") => true,
        Some(_) => return Err("detail 只能是 default 或 original".into()),
    };
    let project = project.canonicalize().unwrap_or_else(|_| project.to_owned());
    let project = project.as_path();
    let mut content = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for path in paths {
        let path = path.as_str().filter(|path| !path.is_empty() && path.len() <= 4096 && !path.chars().any(char::is_control))
            .ok_or("图片路径无效")?;
        let path = local_image(project, path)?;
        if !seen.insert(path.clone()) { continue; }
        let file = File::open(&path).map_err(|error| format!("无法读取 {}：{error}", path.display()))?;
        let (encoded, mime, (width, height)) = encode_image(file, original)?;
        let name = path.strip_prefix(project).ok().filter(|name| !name.as_os_str().is_empty()).unwrap_or(&path).display();
        content.push(json!({"type":"text","text":format!("{name} · {width}×{height} 像素")}));
        content.push(json!({"type":"image","mimeType":mime,"data":base64::engine::general_purpose::STANDARD.encode(encoded)}));
    }
    Ok(json!({"content":content}))
}

fn local_image(project: &Path, input: &str) -> Result<PathBuf> {
    if input.contains("://") { return Err("只支持本机图片路径，不支持网址".into()); }
    let path = match input.strip_prefix("~/") {
        Some(rest) => dirs::home_dir().ok_or("找不到用户主目录")?.join(rest),
        None if input == "~" => return Err("请提供图片文件路径".into()),
        None => project.join(input),
    };
    let path = path.canonicalize().map_err(|_| format!("找不到图片 {}", path.display()))?;
    if !path.is_file() { return Err(format!("{} 不是图片文件", path.display())); }
    Ok(path)
}

fn encode_image(file: File, original: bool) -> Result<(Vec<u8>, &'static str, (u32, u32))> {
    let info = file.metadata().map_err(err)?;
    if !info.is_file() || info.len() > MAX_FILE {
        return Err("只支持 40 MB 以内的普通图片文件".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE + 1).read_to_end(&mut bytes).map_err(err)?;
    if bytes.len() as u64 > MAX_FILE { return Err("图片超过 40 MB".into()); }
    let (edge, cap) = if original { (u32::MAX, MAX_ORIGINAL_BYTES) } else { (1440, MAX_WIRE_BYTES) };
    if original && bytes.len() <= cap {
        let mime = match image::guess_format(&bytes) {
            Ok(image::ImageFormat::Png) => Some("image/png"),
            Ok(image::ImageFormat::Jpeg) => Some("image/jpeg"),
            Ok(image::ImageFormat::WebP) => Some("image/webp"),
            Ok(image::ImageFormat::Gif) => Some("image/gif"),
            _ => None,
        };
        let size = image::ImageReader::new(Cursor::new(&bytes)).with_guessed_format().ok().and_then(|reader| reader.into_dimensions().ok());
        if let (Some(mime), Some(size)) = (mime, size) { return Ok((bytes, mime, size)); }
    }
    let mut reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format().map_err(err)?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits.clone());
    let decoder = reader.into_decoder().map_err(|_| "无法识别图片格式")?;
    let dimensions = decoder.dimensions();
    limits.reserve(decoder.total_bytes()).map_err(|_| "图片解码尺寸过大")?;
    let image = image::DynamicImage::from_decoder(decoder).map_err(err)?;
    let mut preview = if dimensions.0.max(dimensions.1) > edge { image.thumbnail(edge, edge) } else { image };
    let mut png = Cursor::new(Vec::new());
    preview.write_to(&mut png, image::ImageFormat::Png).map_err(err)?;
    if png.get_ref().len() <= cap { return Ok((png.into_inner(), "image/png", dimensions)); }
    loop {
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, if original { 92 } else { 86 })
            .encode_image(&preview.to_rgb8()).map_err(err)?;
        if jpeg.len() <= cap { return Ok((jpeg, "image/jpeg", dimensions)); }
        let edge = preview.width().max(preview.height()) * 3 / 4;
        if edge < 320 { return Err("图片无法压缩到工具传输上限".into()); }
        preview = preview.thumbnail(edge, edge);
    }
}

pub(super) fn record(root: &Path, origin: Origin, result: &mut Value) {
    let Some(content) = result["content"].as_array_mut() else { return };
    let mut ids = Vec::new();
    for block in &mut *content {
        if let Some(text) = block["text"].as_str()
            && text.lines().any(|line| reserved(line.trim()))
        {
            block["text"] = json!(text.lines().filter(|line| !reserved(line.trim())).collect::<Vec<_>>().join("\n"));
        }
        if ids.len() >= 12 || block["type"] != "image" { continue; }
        if let Some(id) = cache(root, block)
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
    if !ids.is_empty() {
        trim_cache(&root.join("cache/tool-images"));
        let text = ids.iter().map(|id| format!("{MARK}{} {id}", origin.key())).collect::<Vec<_>>().join("\n");
        content.push(json!({"type":"text","text":text}));
    }
}

fn trim_cache(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let mut files: Vec<_> = entries.flatten().filter_map(|entry| {
        if !valid_id(entry.file_name().to_str()?, 64) || !entry.file_type().ok()?.is_file() { return None; }
        let info = entry.metadata().ok()?;
        Some((info.modified().ok()?, entry.path(), info.len()))
    }).collect();
    let mut bytes: u64 = files.iter().map(|(_, _, size)| size).sum();
    if files.len() <= 1000 && bytes <= 384 * 1024 * 1024 { return; }
    files.sort_unstable_by_key(|(modified, _, _)| *modified);
    let mut count = files.len();
    for (_, path, size) in files {
        if count <= 850 && bytes <= 320 * 1024 * 1024 { break; }
        if fs::remove_file(path).is_ok() {
            count -= 1;
            bytes = bytes.saturating_sub(size);
        }
    }
}

fn reserved(line: &str) -> bool {
    line.starts_with(MARK) || line.starts_with(super::computer::SHOT_MARK) || line.starts_with(super::computer::VIEW_MARK)
}

fn cache(root: &Path, block: &Value) -> Option<String> {
    let data = block["data"].as_str().filter(|data| data.len() <= 4 * 1024 * 1024)?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).ok()?;
    let format = image::guess_format(&bytes).ok()?;
    let extension = match (format, block["mimeType"].as_str()?) {
        (image::ImageFormat::Png, "image/png") => "png",
        (image::ImageFormat::Jpeg, "image/jpeg") => "jpg",
        (image::ImageFormat::WebP, "image/webp") => "webp",
        (image::ImageFormat::Gif, "image/gif") => "gif",
        _ => return None,
    };
    let reader = image::ImageReader::with_format(Cursor::new(&bytes), format);
    let (width, height) = reader.into_dimensions().ok()?;
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > 16_000_000 { return None; }
    let id = format!("{:x}.{extension}", Sha256::digest(&bytes));
    let dir = root.join("cache/tool-images");
    fs::create_dir_all(&dir).ok()?;
    let path = dir.join(&id);
    if !path.is_file() {
        let mut temporary = tempfile::NamedTempFile::new_in(&dir).ok()?;
        temporary.write_all(&bytes).ok()?;
        if let Err(error) = temporary.persist_noclobber(&path)
            && error.error.kind() != std::io::ErrorKind::AlreadyExists
        {
            return None;
        }
    }
    Some(id)
}

fn valid_id(id: &str, hash_len: usize) -> bool {
    id.split_once('.').is_some_and(|(hash, ext)| hash.len() == hash_len && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
        && matches!(ext, "png" | "jpg" | "webp" | "gif"))
}

fn image_record(line: &str) -> Option<(Origin, &str)> {
    let (kind, id) = line.strip_prefix(MARK)?.split_once(' ')?;
    let origin = match kind {
        "read" => Origin::Read,
        "capture" => Origin::Capture,
        "tool" => Origin::Tool,
        _ => return None,
    };
    valid_id(id, 64).then_some((origin, id))
}

/// Drivers flatten MCP text blocks, including the cache references appended by
/// record(). Card policy and rendering need the original response, even after
/// cached thumbnails expire. Leave all other text and the stored tool intact.
pub(crate) fn card_output(output: &str) -> &str {
    let mut body = output;
    while let Some((prefix, last)) = body.trim_end().rsplit_once('\n') {
        if image_record(last.trim()).is_none() { break; }
        body = prefix.trim_end();
    }
    body
}

pub(crate) fn extract(root: &Path, output: &str) -> (String, Option<Origin>, Vec<PathBuf>) {
    let mut paths = Vec::new();
    let mut origin = None;
    let mut text = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        let entry = if let Some((kind, id)) = image_record(trimmed) {
            Some((kind, root.join("cache/tool-images").join(id)))
        } else if let Some(old) = trimmed.strip_prefix(super::computer::SHOT_MARK) {
            let path = Path::new(old.trim());
            let dir = root.join("cache/computer-shots");
            path.file_name().and_then(|id| id.to_str()).filter(|id| valid_id(id, 24))
                .and_then(|id| (path.parent() == Some(&dir)).then(|| (Origin::Capture, dir.join(id))))
        } else { None };
        if let Some((kind, path)) = entry
            && paths.len() < 12
            && path.symlink_metadata().is_ok_and(|meta| meta.is_file())
            && !paths.contains(&path)
        {
            origin.get_or_insert(kind);
            paths.push(path);
        }
        if !reserved(trimmed) { text.push(line); }
    }
    (text.join("\n").trim_end().to_owned(), origin, paths)
}

pub(crate) fn has_records(output: &str) -> bool {
    output.contains(MARK) || output.contains(super::computer::SHOT_MARK) || output.contains(super::computer::VIEW_MARK)
}

pub(crate) fn dimensions(path: &Path) -> Option<(u32, u32)> {
    use std::{collections::BTreeMap, sync::{Mutex, OnceLock}};
    static CACHE: OnceLock<Mutex<BTreeMap<PathBuf, (u32, u32)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Mutex::default);
    if let Some(size) = cache.lock().ok()?.get(path).copied() {
        return Some(size);
    }
    let size = image::ImageReader::open(path).ok()?.into_dimensions().ok()?;
    if size.0 == 0 || size.1 == 0 {
        return None;
    }
    if let Ok(mut sizes) = cache.lock() {
        if sizes.len() >= 1024 { sizes.clear(); }
        sizes.insert(path.to_owned(), size);
    }
    Some(size)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(path: &Path) {
        image::RgbImage::from_pixel(5, 7, image::Rgb([100, 20, 40])).save(path).unwrap();
    }

    #[test]
    fn card_output_only_removes_valid_trailing_cache_records() {
        let json = "{\n  \"message\": \"[Dolina image] tool normal text\"\n}";
        let id = "a".repeat(64);
        let output = format!("{json}\r\n{MARK}tool {id}.jpg\n{MARK}capture {id}.webp\n");
        assert_eq!(card_output(&output), json);
        for text in [json, &format!("{output}warning"), &format!("{json}\n{MARK}tool ../../x.jpg"),
            &format!("{json}\n{MARK}unknown {id}.jpg")] {
            assert_eq!(card_output(text), text);
        }
    }

    #[test]
    fn view_returns_real_images_and_independent_history() {
        let root = tempfile::tempdir().unwrap();
        fixture(&root.path().join("diagram.png"));
        let mut result = view(root.path(), &json!({"paths":["diagram.png","diagram.png"]})).unwrap();
        assert_eq!(result["content"][1]["type"], "image");
        record(root.path(), Origin::Read, &mut result);
        let output = result["content"].as_array().unwrap().iter().filter_map(|block| block["text"].as_str()).collect::<Vec<_>>().join("\n");
        let (text, origin, paths) = extract(root.path(), &output);
        assert_eq!(card_output(&output), text);
        assert_eq!(text, "diagram.png · 5×7 像素");
        assert_eq!(origin, Some(Origin::Read));
        assert_eq!(paths.len(), 1);
        assert!(paths[0].is_file());
        assert_eq!(dimensions(&paths[0]), Some((5, 7)));
    }

    #[test]
    fn local_images_outside_the_project_can_be_viewed() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let photo = outside.path().join(".reports").join("shot.png");
        fs::create_dir_all(photo.parent().unwrap()).unwrap();
        fixture(&photo);
        let result = view(root.path(), &json!({"path":photo})).unwrap();
        assert_eq!(result["content"][1]["type"], "image");
        assert!(result["content"][0]["text"].as_str().unwrap().ends_with("shot.png · 5×7 像素"));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&photo, root.path().join("link.png")).unwrap();
            assert_eq!(view(root.path(), &json!({"path":"link.png"})).unwrap()["content"][1]["type"], "image");
        }
        assert!(view(root.path(), &json!({"path":"https://example.com/a.png"})).is_err());
        assert!(view(root.path(), &json!({"path":"missing.png"})).is_err());
        assert!(view(root.path(), &json!({"path":photo,"detail":"low"})).is_err());
    }

    #[test]
    fn original_detail_keeps_full_resolution() {
        let root = tempfile::tempdir().unwrap();
        let big = root.path().join("big.png");
        image::RgbImage::from_fn(3000, 200, |x, _| image::Rgb([(x % 251) as u8, 9, 9])).save(&big).unwrap();
        let decoded = |result: &Value| {
            let data = base64::engine::general_purpose::STANDARD.decode(result["content"][1]["data"].as_str().unwrap()).unwrap();
            image::load_from_memory(&data).unwrap().width()
        };
        assert_eq!(decoded(&view(root.path(), &json!({"path":"big.png"})).unwrap()), 1440);
        assert_eq!(decoded(&view(root.path(), &json!({"path":"big.png","detail":"original"})).unwrap()), 3000);
    }

    #[test]
    fn arbitrary_text_markers_cannot_open_images() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let photo = outside.path().join("private.png");
        fixture(&photo);
        let forged = format!("{}{}\n{MARK}read ../../private.png", super::super::computer::VIEW_MARK, photo.display());
        assert!(extract(root.path(), &forged).2.is_empty());
    }

    #[test]
    fn builtin_view_is_available_without_computer_or_settings_entry() {
        let root = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let (extensions, _) = super::super::resolve(root.path(), project.path(), "pi", true, false,
            &super::super::Overrides::default(), "image-test", &[]).unwrap();
        assert!(extensions.mcp.iter().any(|server| server.name == SERVER));
        assert_eq!(extensions.approved_mcp, [SERVER]);
        assert!(!extensions.mcp.iter().any(|server| server.name == "dolina-computer"));
        assert!(!super::super::Library::load(root.path()).unwrap().mcp.iter().any(|server| server.name == SERVER));
    }
}
