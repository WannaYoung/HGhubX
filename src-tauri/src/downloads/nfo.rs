//! Kodi/Jellyfin-compatible TV show NFO next to poster.jpg.

use std::path::Path;

#[derive(Debug, Clone, Default)]
pub struct SeriesNfo {
    pub title: String,
    pub plot: String,
    pub tags: Vec<String>,
    pub score: Option<f64>,
    pub author: Option<String>,
    pub episode_count: Option<u32>,
    pub finished: Option<bool>,
}

fn xml_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_control() && c != '\n' && c != '\r' && c != '\t' => {}
            c => out.push(c),
        }
    }
    out
}

/// Build a minimal `<tvshow>` NFO body. File name is `{title}.nfo` beside poster.
pub fn render_tvshow_nfo(meta: &SeriesNfo) -> String {
    let title = xml_escape(meta.title.trim());
    let plot = xml_escape(meta.plot.trim());
    let mut body = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<tvshow>
"#,
    );
    body.push_str(&format!("  <title>{title}</title>\n"));
    body.push_str(&format!("  <showtitle>{title}</showtitle>\n"));
    if !plot.is_empty() {
        body.push_str(&format!("  <plot>{plot}</plot>\n"));
        body.push_str(&format!("  <outline>{plot}</outline>\n"));
    }
    for tag in &meta.tags {
        let t = tag.trim();
        if t.is_empty() {
            continue;
        }
        let escaped = xml_escape(t);
        body.push_str(&format!("  <genre>{escaped}</genre>\n"));
        body.push_str(&format!("  <tag>{escaped}</tag>\n"));
    }
    if let Some(score) = meta.score.filter(|s| *s > 0.0) {
        body.push_str("  <ratings>\n");
        body.push_str("    <rating name=\"default\" max=\"10\">\n");
        body.push_str(&format!("      <value>{score:.1}</value>\n"));
        body.push_str("    </rating>\n");
        body.push_str("  </ratings>\n");
        body.push_str(&format!("  <rating>{score:.1}</rating>\n"));
    }
    if let Some(ref author) = meta.author {
        let name = author.trim();
        if !name.is_empty() {
            let escaped = xml_escape(name);
            body.push_str("  <actor>\n");
            body.push_str(&format!("    <name>{escaped}</name>\n"));
            body.push_str("    <role>Author</role>\n");
            body.push_str("  </actor>\n");
        }
    }
    if let Some(count) = meta.episode_count.filter(|c| *c > 0) {
        body.push_str(&format!("  <episode>{count}</episode>\n"));
    }
    if let Some(finished) = meta.finished {
        body.push_str(&format!(
            "  <status>{}</status>\n",
            if finished { "Ended" } else { "Continuing" }
        ));
    }
    body.push_str("</tvshow>\n");
    body
}

/// Write `{title}.nfo` under `series_dir`. Skips empty title. Overwrites when plot/tags arrive.
pub fn write_series_nfo(series_dir: &Path, meta: &SeriesNfo) -> Result<(), String> {
    let title = meta.title.trim();
    if title.is_empty() {
        return Ok(());
    }
    let path = series_dir.join(format!("{title}.nfo"));
    // Refresh when we have plot/tags, or create if missing.
    let has_body = !meta.plot.trim().is_empty() || !meta.tags.is_empty();
    if path.is_file() && !has_body {
        return Ok(());
    }
    let xml = render_tvshow_nfo(meta);
    // 每集入队都会调用：内容没变就不重写，避免无谓磁盘写入与媒体库重扫。
    if std::fs::read(&path).is_ok_and(|old| old == xml.as_bytes()) {
        return Ok(());
    }
    std::fs::write(&path, xml.as_bytes()).map_err(|e| format!("写入 NFO 失败：{e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_and_plot() {
        let xml = render_tvshow_nfo(&SeriesNfo {
            title: "爱&情<戏>".into(),
            plot: "简介 \"测试\"".into(),
            tags: vec!["甜宠".into(), "穿越".into()],
            score: Some(8.5),
            author: Some("作者".into()),
            episode_count: Some(80),
            finished: Some(true),
        });
        assert!(xml.contains("<title>爱&amp;情&lt;戏&gt;</title>"));
        assert!(xml.contains("<plot>简介 &quot;测试&quot;</plot>"));
        assert!(xml.contains("<genre>甜宠</genre>"));
        assert!(xml.contains("<status>Ended</status>"));
        assert!(xml.contains("<value>8.5</value>"));
    }
}
