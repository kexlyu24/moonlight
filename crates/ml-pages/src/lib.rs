//! Internal moonlight:// pages assets, routing, and HTML templates.
//!
//! Provides handlers and renderers for internal browser pages:
//! - New Tab (`moonlight://newtab` and `about:newtab`)
//! - Settings (`moonlight://settings`)
//! - Extensions (`moonlight://extensions`)
//! - History (`moonlight://history`)
//! - Bookmarks (`moonlight://bookmarks`)
//! - Downloads (`moonlight://downloads`)
//! - Error pages (`moonlight://error`)

use url::Url;

/// Classification of internal Moonlight pages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InternalPage {
    NewTab,
    Settings,
    Extensions,
    History,
    Bookmarks,
    Downloads,
    Error {
        title: String,
        description: String,
        target_url: Option<String>,
    },
}

/// HTTP-style response for an internal page request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InternalPageResponse {
    pub status: u16,
    pub content_type: &'static str,
    pub body: String,
}

/// Check if a URL targets an internal browser page.
pub fn is_internal_url(url: &Url) -> bool {
    parse_internal_url(url).is_some()
}

/// Parse a URL into its corresponding `InternalPage`, if valid.
pub fn parse_internal_url(url: &Url) -> Option<InternalPage> {
    match url.scheme() {
        "moonlight" => {
            let host_or_path = match url.host_str() {
                Some(host) => host,
                None => url.path().trim_start_matches('/'),
            };

            match host_or_path {
                "newtab" => Some(InternalPage::NewTab),
                "settings" => Some(InternalPage::Settings),
                "extensions" => Some(InternalPage::Extensions),
                "history" => Some(InternalPage::History),
                "bookmarks" => Some(InternalPage::Bookmarks),
                "downloads" => Some(InternalPage::Downloads),
                "error" => {
                    let desc = url
                        .query_pairs()
                        .find(|(k, _)| k == "desc")
                        .map(|(_, v)| v.into_owned())
                        .unwrap_or_else(|| ml_i18n::text("error-offline"));
                    let target = url
                        .query_pairs()
                        .find(|(k, _)| k == "url")
                        .map(|(_, v)| v.into_owned());
                    Some(InternalPage::Error {
                        title: ml_i18n::text("error-title"),
                        description: desc,
                        target_url: target,
                    })
                }
                _ => None,
            }
        }
        "about" => {
            if url.path() == "newtab" {
                Some(InternalPage::NewTab)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Render the HTML content for an internal page.
pub fn render_internal_page(page: &InternalPage) -> InternalPageResponse {
    let body = match page {
        InternalPage::NewTab => render_newtab_html(),
        InternalPage::Settings => {
            render_placeholder_page("Settings", "Browser preferences and configuration.")
        }
        InternalPage::Extensions => {
            render_placeholder_page("Extensions", "Manage Manifest V3 Chrome extensions.")
        }
        InternalPage::History => {
            render_placeholder_page("History", "Browsing history and recent sessions.")
        }
        InternalPage::Bookmarks => {
            render_placeholder_page("Bookmarks", "Saved bookmarks and bookmarks bar.")
        }
        InternalPage::Downloads => {
            render_placeholder_page("Downloads", "Active and completed downloads.")
        }
        InternalPage::Error {
            title,
            description,
            target_url,
        } => render_error_html(title, description, target_url.as_deref()),
    };

    InternalPageResponse {
        status: 200,
        content_type: "text/html; charset=utf-8",
        body,
    }
}

fn base64_encode(data: &[u8]) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut result = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0];
        let b1 = if chunk.len() > 1 { chunk[1] } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] } else { 0 };
        result.push(CHARS[(b0 >> 2) as usize] as char);
        result.push(CHARS[(((b0 & 3) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            result.push(CHARS[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            result.push('=');
        }
        if chunk.len() > 2 {
            result.push(CHARS[(b2 & 0x3f) as usize] as char);
        } else {
            result.push('=');
        }
    }
    result
}

/// Convert an internal page response to a `data:text/html;charset=utf-8;base64,...` URL for engine loading.
pub fn to_data_url(response: &InternalPageResponse) -> Option<Url> {
    let encoded = base64_encode(response.body.as_bytes());
    let mime = response
        .content_type
        .split(';')
        .next()
        .unwrap_or("text/html");
    Url::parse(&format!("data:{mime};charset=utf-8;base64,{encoded}")).ok()
}

const NEWTAB_HTML: &str = r##"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>New Tab</title>
  <style>
    :root {
      --bg: #0E1117;
      --s1: #161A23;
      --s2: #262C3D;
      --si: #2C3343;
      --st: #262B38;
      --b: #2A3142;
      --fg: #E6E9F2;
      --muted: #94A3B8;
      --moon: #C7A6FF;
      --accent: #8FB3FF;
    }
    * { box-sizing: border-box; margin: 0; padding: 0; }
    body {
      background: var(--bg);
      color: var(--fg);
      font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, Inter, Helvetica, sans-serif;
      min-height: 100vh;
      display: flex;
      flex-direction: column;
      align-items: center;
      overflow-x: hidden;
      position: relative;
    }
    a { color: inherit; text-decoration: none; }
    .glow {
      position: absolute;
      top: 0;
      left: 0;
      right: 0;
      height: 380px;
      background: radial-gradient(ellipse at 50% 0%, #252E47 0%, rgba(14, 17, 23, 0) 75%);
      pointer-events: none;
      z-index: 0;
    }
    .wrap {
      position: relative;
      z-index: 1;
      width: 100%;
      max-width: 620px;
      padding: 110px 20px 40px;
      display: flex;
      flex-direction: column;
      align-items: center;
    }
    .brand {
      display: flex;
      flex-direction: column;
      align-items: center;
      gap: 12px;
      margin-bottom: 28px;
    }
    .brand svg {
      width: 44px;
      height: 44px;
      filter: drop-shadow(0 0 16px rgba(199, 166, 255, 0.45));
    }
    .brand-name {
      font-size: 26px;
      font-weight: 600;
      letter-spacing: -0.02em;
      color: #E6E9F2;
    }
    .search-form {
      width: 100%;
      max-width: 580px;
      margin-bottom: 36px;
    }
    .search-box {
      width: 100%;
      height: 50px;
      background: #2C3343;
      border: 1px solid #2A3142;
      border-radius: 9999px;
      padding: 0 20px;
      display: flex;
      align-items: center;
      gap: 12px;
      transition: all 0.15s ease;
    }
    .search-box:focus-within {
      border-color: #8FB3FF;
      box-shadow: 0 0 0 3px rgba(143, 179, 255, 0.25);
    }
    .search-box input {
      width: 100%;
      background: transparent;
      border: none;
      outline: none;
      color: #E6E9F2;
      font-size: 15px;
    }
    .search-box input::placeholder { color: var(--muted); }
    .shortcuts {
      display: flex;
      justify-content: center;
      gap: 20px;
      width: 100%;
      margin-bottom: 44px;
    }
    .shortcut-item {
      display: flex;
      flex-direction: column;
      align-items: center;
      width: 76px;
      text-align: center;
    }
    .shortcut-tile {
      width: 66px;
      height: 66px;
      background: #262B38;
      border: 1px solid #2A3142;
      border-radius: 14px;
      display: flex;
      align-items: center;
      justify-content: center;
      font-size: 24px;
      font-weight: 700;
      color: #E6E9F2;
      transition: all 0.15s ease;
      cursor: pointer;
    }
    .shortcut-tile:hover {
      background: #2F3646;
      border-color: #8FB3FF;
      transform: translateY(-2px);
    }
    .shortcut-label {
      font-size: 12px;
      font-weight: 500;
      color: #E6E9F2;
      margin-top: 8px;
      line-height: 1.25;
      max-width: 80px;
    }
    .stats-container {
      width: 100%;
      max-width: 580px;
      display: grid;
      grid-template-columns: 1fr 1fr 1fr;
      text-align: center;
      margin-top: 8px;
    }
    .stat-col {
      display: flex;
      flex-direction: column;
      align-items: center;
      justify-content: center;
      padding: 0 8px;
    }
    .stat-val {
      font-size: 24px;
      font-weight: 700;
      color: #E6E9F2;
      letter-spacing: -0.01em;
    }
    .stat-lbl {
      font-size: 12px;
      color: #94A3B8;
      margin-top: 4px;
      line-height: 1.3;
    }
    .privacy-notice {
      margin-top: 24px;
      font-size: 11px;
      color: #64748B;
      text-align: center;
    }
  </style>
</head>
<body>
  <div class="glow"></div>
  <div class="wrap">
    <div class="brand">
      <svg width="44" height="44" viewBox="0 0 24 24" fill="#C7A6FF" stroke="#C7A6FF" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z"/></svg>
      <span class="brand-name">Moonlight</span>
    </div>

    <form class="search-form" action="https://duckduckgo.com/" method="GET">
      <div class="search-box">
        <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="#94A3B8" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="11" cy="11" r="8"/><path d="m21 21-4.3-4.3"/></svg>
        <input type="text" name="q" placeholder="__SEARCH_PLACEHOLDER__" autofocus autocomplete="off" />
      </div>
    </form>

    <div class="shortcuts">
      <a class="shortcut-item" href="https://github.com/">
        <div class="shortcut-tile">G</div>
        <span class="shortcut-label">__GH_LABEL__</span>
      </a>
      <a class="shortcut-item" href="https://docs.rs/">
        <div class="shortcut-tile">D</div>
        <span class="shortcut-label">__DOCS_LABEL__</span>
      </a>
      <a class="shortcut-item" href="https://stackoverflow.com/">
        <div class="shortcut-tile">S</div>
        <span class="shortcut-label">__SO_LABEL__</span>
      </a>
      <a class="shortcut-item" href="https://developer.mozilla.org/">
        <div class="shortcut-tile">M</div>
        <span class="shortcut-label">__MDN_LABEL__</span>
      </a>
      <a class="shortcut-item" href="javascript:void(0)">
        <div class="shortcut-tile" style="border-style: dashed;"><svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="#94A3B8" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M5 12h14"/><path d="M12 5v14"/></svg></div>
        <span class="shortcut-label">__ADD_LABEL__</span>
      </a>
    </div>

    <div class="stats-container">
      <div class="stat-col">
        <div class="stat-val">1,428</div>
        <div class="stat-lbl">__STAT_TRACKERS__</div>
      </div>
      <div class="stat-col">
        <div class="stat-val">118 MB</div>
        <div class="stat-lbl">__STAT_RAM__</div>
      </div>
      <div class="stat-col">
        <div class="stat-val">~14.2s</div>
        <div class="stat-lbl">__STAT_LOADTIME__</div>
      </div>
    </div>
    <div class="privacy-notice">__PRIVACY_CAPTION__</div>
  </div>
</body>
</html>
"##;

fn render_newtab_html() -> String {
    NEWTAB_HTML
        .replace(
            "__SEARCH_PLACEHOLDER__",
            &ml_i18n::text("newtab-search-placeholder"),
        )
        .replace("__GH_LABEL__", &ml_i18n::text("newtab-shortcut-github"))
        .replace("__DOCS_LABEL__", &ml_i18n::text("newtab-shortcut-docs"))
        .replace("__SO_LABEL__", &ml_i18n::text("newtab-shortcut-so"))
        .replace("__MDN_LABEL__", &ml_i18n::text("newtab-shortcut-mdn"))
        .replace("__ADD_LABEL__", &ml_i18n::text("newtab-shortcut-add"))
        .replace("__STAT_TRACKERS__", &ml_i18n::text("newtab-stat-trackers"))
        .replace("__STAT_RAM__", &ml_i18n::text("newtab-stat-ram"))
        .replace("__STAT_LOADTIME__", &ml_i18n::text("newtab-stat-loadtime"))
        .replace(
            "__PRIVACY_CAPTION__",
            &ml_i18n::text("newtab-privacy-caption"),
        )
}

fn render_placeholder_page(title: &str, description: &str) -> String {
    format!(
        r#"<!DOCTYPE html><html><head><meta charset="utf-8"><title>{title} - Moonlight</title><style>body {{ background: #0E1117; color: #E6E9F2; font-family: sans-serif; padding: 40px; }} .card {{ background: #161A23; border: 1px solid #2A3142; border-radius: 8px; padding: 24px; max-width: 680px; margin: 0 auto; }} h1 {{ font-size: 22px; margin-bottom: 8px; }} p {{ color: #94A3B8; font-size: 14px; }}</style></head><body><div class="card"><h1>{title}</h1><p>{description}</p></div></body></html>"#
    )
}

fn render_error_html(title: &str, description: &str, target_url: Option<&str>) -> String {
    let url_display = target_url.map(|u| format!(r#"<p style="margin-top:10px;color:#94A3B8;font-size:13px;">Target: <code>{u}</code></p>"#)).unwrap_or_default();
    format!(
        r#"<!DOCTYPE html><html><head><meta charset="utf-8"><title>{title} - Moonlight</title><style>body {{ background: #0E1117; color: #E6E9F2; font-family: sans-serif; display: flex; justify-content: center; align-items: center; min-height: 100vh; margin: 0; }} .card {{ background: #161A23; border: 1px solid #2A3142; border-radius: 12px; padding: 32px; max-width: 500px; text-align: center; }} h1 {{ font-size: 20px; margin-bottom: 12px; }} p {{ color: #94A3B8; font-size: 14px; }} .btn {{ display: inline-block; margin-top: 20px; padding: 8px 16px; background: #262C3D; border: 1px solid #2A3142; border-radius: 6px; color: #E6E9F2; text-decoration: none; font-size: 13px; }}</style></head><body><div class="card"><h1>{title}</h1><p>{description}</p>{url_display}<a class="btn" href="javascript:location.reload()">Reload Page</a></div></body></html>"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_internal_urls() {
        assert_eq!(
            parse_internal_url(&Url::parse("moonlight://newtab").unwrap()),
            Some(InternalPage::NewTab)
        );
        assert_eq!(
            parse_internal_url(&Url::parse("about:newtab").unwrap()),
            Some(InternalPage::NewTab)
        );
        assert_eq!(
            parse_internal_url(&Url::parse("moonlight://settings").unwrap()),
            Some(InternalPage::Settings)
        );
        assert_eq!(
            parse_internal_url(&Url::parse("moonlight://extensions").unwrap()),
            Some(InternalPage::Extensions)
        );
        let error = Url::parse("moonlight://error?desc=Offline&url=https://example.com").unwrap();
        assert!(matches!(
            parse_internal_url(&error),
            Some(InternalPage::Error { .. })
        ));
        assert_eq!(
            parse_internal_url(&Url::parse("https://duckduckgo.com/").unwrap()),
            None
        );
    }

    #[test]
    fn test_render_newtab_contains_fluent_strings() {
        let resp = render_internal_page(&InternalPage::NewTab);
        assert_eq!(resp.status, 200);
        assert!(resp.body.contains("Moonlight"));
        assert!(resp.body.contains("Search DuckDuckGo or type a URL"));
        assert!(resp.body.contains("GitHub"));
        assert!(resp.body.contains("docs.rs"));
        assert!(resp.body.contains("Stack Overflow"));
        assert!(resp.body.contains("MDN"));
        assert!(resp.body.contains("1,428"));
        assert!(resp.body.contains("118 MB"));
        assert!(resp.body.contains("Zero telemetry transmitted"));
    }

    #[test]
    fn test_to_data_url_generation() {
        let resp = render_internal_page(&InternalPage::NewTab);
        let data_url = to_data_url(&resp).expect("must generate valid data url");
        assert_eq!(data_url.scheme(), "data");
        assert!(data_url
            .to_string()
            .starts_with("data:text/html;charset=utf-8;base64,"));
    }
}
