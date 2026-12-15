use std::fs;
use std::io::Read as _;
use std::path::Path;

use super::{Result, catalog, err, write_private};

pub(super) const MAX_DOCUMENT: u64 = 20 * 1024 * 1024;

pub(super) fn supported(path: &Path) -> bool {
    matches!(
        ext(path).as_str(),
        "txt" | "md" | "pdf" | "docx" | "html" | "htm"
    )
}

fn ext(path: &Path) -> String {
    path.extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn html_text(html: &str) -> String {
    let document = scraper::Html::parse_document(html);
    let selector =
        scraper::Selector::parse("title, h1, h2, h3, h4, p, li, pre, blockquote, td, dd")
            .expect("static HTML selector");
    let mut out = String::new();
    for node in document.select(&selector) {
        if node
            .ancestors()
            .filter_map(scraper::ElementRef::wrap)
            .any(|parent| {
                matches!(
                    parent.value().name(),
                    "script" | "style" | "noscript" | "template" | "nav" | "footer"
                )
            })
        {
            continue;
        }
        let text = node
            .descendants()
            .filter_map(|text| {
                let value = text.value().as_text()?;
                (!text
                    .ancestors()
                    .filter_map(scraper::ElementRef::wrap)
                    .any(|parent| {
                        matches!(
                            parent.value().name(),
                            "script" | "style" | "noscript" | "template"
                        )
                    }))
                .then_some(value.text.as_ref())
            })
            .collect::<Vec<_>>()
            .join(" ");
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() {
            continue;
        }
        if matches!(node.value().name(), "title" | "h1" | "h2" | "h3" | "h4") {
            out.push_str("# ");
        }
        out.push_str(&text);
        out.push_str("\n\n");
        if out.len() > MAX_DOCUMENT as usize {
            break;
        }
    }
    out
}

fn docx_text(path: &Path) -> Result<String> {
    let file = fs::File::open(path).map_err(err)?;
    let mut archive = zip::ZipArchive::new(file).map_err(err)?;
    let entry = archive.by_name("word/document.xml").map_err(err)?;
    if entry.size() > MAX_DOCUMENT {
        return Err("DOCX 正文超过 20 MB".into());
    }
    let mut body = String::new();
    entry
        .take(MAX_DOCUMENT + 1)
        .read_to_string(&mut body)
        .map_err(err)?;
    if body.len() as u64 > MAX_DOCUMENT {
        return Err("DOCX 正文超过 20 MB".into());
    }
    let mut reader = quick_xml::Reader::from_str(&body);
    let mut result = String::new();
    let mut in_text = false;
    loop {
        use quick_xml::events::Event;
        match reader.read_event().map_err(err)? {
            Event::Eof => break,
            Event::Start(item) if item.local_name().as_ref() == b"t" => in_text = true,
            Event::End(item) if item.local_name().as_ref() == b"t" => in_text = false,
            Event::End(item) if item.local_name().as_ref() == b"p" => result.push_str("\n\n"),
            Event::Text(text) if in_text => result.push_str(&text.decode().map_err(err)?),
            Event::GeneralRef(item) if in_text => {
                let name = item.decode().map_err(err)?;
                let reference = format!("&{name};");
                if let Ok(value) = quick_xml::escape::unescape(&reference) {
                    result.push_str(&value);
                }
            }
            _ => {}
        }
    }
    Ok(result)
}

pub(super) fn text(path: &Path) -> Result<String> {
    match ext(path).as_str() {
        "md" | "txt" => fs::read_to_string(path).map_err(err),
        "html" | "htm" => fs::read_to_string(path)
            .map(|text| html_text(&text))
            .map_err(err),
        "docx" => docx_text(path),
        "pdf" => {
            let pdf = lopdf::Document::load(path).map_err(err)?;
            let mut text = String::new();
            for page in pdf.get_pages().keys().take(250) {
                let Ok(content) = pdf.extract_text(&[*page]) else {
                    continue;
                };
                if !content.trim().is_empty() {
                    text.push_str(&format!("# 第 {page} 页\n{content}\n\n"));
                }
                if text.len() > MAX_DOCUMENT as usize {
                    break;
                }
            }
            Ok(text)
        }
        _ => Err("不支持此文件类型".into()),
    }
}

pub(super) fn web_url(url: &str) -> Result<reqwest::Url> {
    let url = reqwest::Url::parse(url).map_err(err)?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("网页只支持不带帐密、参数和片段的 HTTPS URL".into());
    }
    Ok(url)
}

pub(super) fn capture_web(url: &str, directory: &Path) -> Result<String> {
    let url = web_url(url)?;
    let reply = catalog::client()?
        .get(url.clone())
        .header("accept", "text/html, text/plain, application/pdf")
        .send()
        .and_then(|reply| reply.error_for_status())
        .map_err(err)?;
    let media = reply
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("");
    let file = match media {
        "text/html" | "application/xhtml+xml" => "网页.html",
        "text/plain" => "网页.txt",
        "application/pdf" => "网页.pdf",
        _ => return Err("网页响应不是 HTML、纯文本或 PDF".into()),
    };
    let mut bytes = Vec::new();
    reply
        .take(MAX_DOCUMENT + 1)
        .read_to_end(&mut bytes)
        .map_err(err)?;
    if bytes.len() as u64 > MAX_DOCUMENT {
        return Err("网页内容超过 20 MB".into());
    }
    write_private(&directory.join(file), &bytes)?;
    for old in ["网页.html", "网页.txt", "网页.pdf"]
        .into_iter()
        .filter(|old| *old != file)
    {
        let path = directory.join(old);
        if path.is_file() {
            std::fs::remove_file(path).map_err(err)?;
        }
    }
    Ok(url.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    #[test]
    fn html_yields_visible_paragraphs_without_scripts_or_navigation() {
        let content = html_text(
            "<title>Title</title><nav><p>ignore navigation</p></nav><h1>Intro</h1><p>Hello &amp; goodbye<script>secret injection</script>.</p>",
        );
        assert!(content.contains("# Intro"));
        assert!(content.contains("Hello & goodbye"));
        assert!(!content.contains("ignore navigation"));
        assert!(!content.contains("secret injection"));
    }

    #[test]
    fn extracts_pdf_page_and_word_paragraph_without_opening_an_external_app() {
        use lopdf::{Document, Object, Stream, dictionary};
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("guide.pdf");
        let mut pdf = Document::with_version("1.5");
        let pages = pdf.new_object_id();
        let font =
            pdf.add_object(dictionary! {"Type"=>"Font","Subtype"=>"Type1","BaseFont"=>"Courier"});
        let resources = pdf.add_object(dictionary! {"Font"=>dictionary!{"F1"=>font}});
        let contents = pdf.add_object(Stream::new(
            dictionary! {},
            b"BT /F1 14 Tf 20 60 Td (Fixture PDF text) Tj ET".to_vec(),
        ));
        let page =
            pdf.add_object(dictionary! {"Type"=>"Page","Parent"=>pages,"Contents"=>contents});
        pdf.objects.insert(pages, Object::Dictionary(dictionary! {
            "Type"=>"Pages","Kids"=>vec![Object::Reference(page)],"Count"=>1,"Resources"=>resources,
            "MediaBox"=>vec![0.into(),0.into(),300.into(),400.into()],
        }));
        let root = pdf.add_object(dictionary! {"Type"=>"Catalog","Pages"=>pages});
        pdf.trailer.set("Root", root);
        pdf.save(&path).unwrap();
        let extracted = text(&path).unwrap();
        assert!(extracted.contains("第 1 页") && extracted.contains("Fixture PDF text"));
        let path = temp.path().join("guide.docx");
        let mut archive = zip::ZipWriter::new(fs::File::create(&path).unwrap());
        archive
            .start_file(
                "word/document.xml",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
        archive.write_all(br#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>First &amp; second</w:t></w:r></w:p></w:body></w:document>"#).unwrap();
        archive.finish().unwrap();
        assert!(text(&path).unwrap().contains("First & second"));
    }
}
