//! skills.sh search API client.

use serde_json::{json, Value};
use std::sync::OnceLock;
use std::time::Duration;

const MAX_SKILLS_SEARCH_BYTES: usize = 2 * 1024 * 1024;

fn shared_skills_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(12))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

pub async fn search_skills_sh(query: &str) -> Result<Vec<Value>, String> {
    let mut resp = shared_skills_client()
        .get("https://skills.sh/api/search")
        .query(&[("q", query.trim()), ("limit", "25")])
        .header("User-Agent", "modelswitcher/0.1")
        .send()
        .await
        .map_err(|e| e.without_url().to_string())?;
    let status = resp.status();
    if let Some(len) = resp.content_length() {
        if len > MAX_SKILLS_SEARCH_BYTES as u64 {
            return Err("搜索响应过大".into());
        }
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| e.without_url().to_string())? {
        if bytes.len().saturating_add(chunk.len()) > MAX_SKILLS_SEARCH_BYTES {
            return Err("搜索响应过大".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    if !status.is_success() {
        return Err(format!("HTTP {}", status.as_u16()));
    }
    let root: Value = serde_json::from_slice(&bytes).map_err(|_| "返回不是有效 JSON".to_string())?;
    let mut out = vec![];
    if let Some(arr) = root.get("skills").and_then(|v| v.as_array()) {
        for o in arr {
            out.push(json!({
                "id": o.get("id").and_then(|v| v.as_str()).unwrap_or(""),
                "source": o.get("source").and_then(|v| v.as_str()).unwrap_or(""),
                "skillId": o.get("skillId").and_then(|v| v.as_str()).unwrap_or(""),
                "name": o.get("name").and_then(|v| v.as_str()).unwrap_or(""),
                "installs": o.get("installs").and_then(|v| v.as_i64()).unwrap_or(0),
            }));
        }
    }
    Ok(out)
}

/// 在 skills.sh 搜索一次本地 Skill，并读取其详情页 JSON-LD 中的完整描述。
pub async fn fetch_skill_sh_description(skill_id: &str) -> Option<(String, String)> {
    let results = search_skills_sh(skill_id).await.ok()?;
    let found = results
        .iter()
        .find(|item| {
            item.get("skillId")
                .and_then(|v| v.as_str())
                .is_some_and(|id| id.eq_ignore_ascii_case(skill_id))
        })
        .or_else(|| {
            results.iter().find(|item| {
                item.get("name")
                    .and_then(|v| v.as_str())
                    .is_some_and(|name| name.eq_ignore_ascii_case(skill_id))
            })
        })?;
    let source = found.get("source").and_then(|v| v.as_str())?;
    let remote_id = found.get("skillId").and_then(|v| v.as_str())?;
    let url = reqwest::Url::parse(&format!("https://www.skills.sh/{source}/{remote_id}")).ok()?;
    if url.host_str() != Some("www.skills.sh") {
        return None;
    }
    let mut resp = shared_skills_client()
        .get(url)
        .header("User-Agent", "modelswitcher/0.1")
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    if resp
        .content_length()
        .is_some_and(|len| len > MAX_SKILLS_SEARCH_BYTES as u64)
    {
        return None;
    }
    let mut bytes = Vec::new();
    while let Ok(Some(chunk)) = resp.chunk().await {
        if bytes.len().saturating_add(chunk.len()) > MAX_SKILLS_SEARCH_BYTES {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    let html = String::from_utf8_lossy(&bytes);
    let description = json_ld_description(&html)?;
    if description.trim().is_empty() {
        return None;
    }
    Some((source.to_string(), description.trim().to_string()))
}

fn json_ld_description(html: &str) -> Option<String> {
    const MARKER: &str = "<script type=\"application/ld+json\"";
    let mut offset = 0;
    while let Some(relative_start) = html[offset..].find(MARKER) {
        let start = offset + relative_start;
        let after_open = html[start..].find('>')? + start + 1;
        let rest = &html[after_open..];
        let end = rest.find("</script>")?;
        let raw = &rest[..end];
        if let Ok(value) = serde_json::from_str::<Value>(raw) {
            if let Some(description) = description_in_json(&value) {
                return Some(description);
            }
        }
        offset = after_open + end + "</script>".len();
    }
    None
}

fn description_in_json(value: &Value) -> Option<String> {
    if let Some(description) = value.get("description").and_then(|v| v.as_str()) {
        return Some(description.to_string());
    }
    if let Some(graph) = value.get("@graph").and_then(|v| v.as_array()) {
        for item in graph {
            if let Some(description) = description_in_json(item) {
                return Some(description);
            }
        }
    }
    if let Some(items) = value.as_array() {
        for item in items {
            if let Some(description) = description_in_json(item) {
                return Some(description);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::json_ld_description;
    use serde_json::json;

    #[test]
    fn reads_full_description_from_json_ld() {
        let html = format!(
            "<html><head><meta name=\"description\" content=\"truncated…\"></head><body><script type=\"application/ld+json\">{}</script></body></html>",
            json!({
                "@context": "https://schema.org",
                "@type": "SoftwareApplication",
                "description": "Full skill description with details."
            })
        );
        assert_eq!(
            json_ld_description(&html).as_deref(),
            Some("Full skill description with details.")
        );
    }
}
