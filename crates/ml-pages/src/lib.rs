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
        InternalPage::Settings => render_settings_html(),
        InternalPage::Extensions => render_extensions_html(),
        InternalPage::History => render_history_html(),
        InternalPage::Bookmarks => render_bookmarks_html(),
        InternalPage::Downloads => render_downloads_html(),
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

fn render_settings_html() -> String {
    let settings_title = ml_i18n::text("settings-title");
    let nav_general = ml_i18n::text("settings-nav-general");
    let nav_privacy = ml_i18n::text("settings-nav-privacy");
    let nav_appearance = ml_i18n::text("settings-nav-appearance");
    let nav_extensions = ml_i18n::text("settings-nav-extensions");
    let nav_downloads = ml_i18n::text("settings-nav-downloads");
    let nav_about = ml_i18n::text("settings-nav-about");

    format!(
        r##"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>{settings_title} - Moonlight</title>
  <style>
    :root {{
      --bg: #0E1117;
      --s1: #161A23;
      --s2: #262C3D;
      --s3: #1D2230;
      --si: #2C3343;
      --b: #2A3142;
      --fg: #E6E9F2;
      --muted: #94A3B8;
      --accent: #8FB3FF;
      --success: #4ADE80;
      --moon: #C7A6FF;
    }}
    * {{ box-sizing: border-box; margin: 0; padding: 0; }}
    body {{
      background: var(--bg);
      color: var(--fg);
      font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
      min-height: 100vh;
      display: flex;
    }}
    .sidebar {{
      width: 240px;
      background: var(--s1);
      border-right: 1px solid var(--b);
      padding: 24px 12px;
      display: flex;
      flex-direction: column;
      gap: 6px;
      flex-shrink: 0;
    }}
    .sidebar-header {{
      display: flex;
      align-items: center;
      gap: 10px;
      padding: 0 12px 18px;
      border-bottom: 1px solid var(--b);
      margin-bottom: 12px;
    }}
    .sidebar-header span {{
      font-size: 17px;
      font-weight: 600;
      color: var(--fg);
    }}
    .nav-link {{
      display: flex;
      align-items: center;
      gap: 10px;
      padding: 9px 12px;
      border-radius: 8px;
      color: var(--muted);
      text-decoration: none;
      font-size: 14px;
      font-weight: 500;
      transition: all 0.15s ease;
    }}
    .nav-link:hover, .nav-link.active {{
      background: var(--s2);
      color: var(--fg);
    }}
    .main-content {{
      flex: 1;
      max-width: 800px;
      padding: 36px 48px;
      overflow-y: auto;
    }}
    .section-card {{
      background: var(--s1);
      border: 1px solid var(--b);
      border-radius: 12px;
      padding: 24px;
      margin-bottom: 24px;
    }}
    .section-title {{
      font-size: 18px;
      font-weight: 600;
      margin-bottom: 16px;
      color: var(--fg);
    }}
    .setting-row {{
      display: flex;
      justify-content: space-between;
      align-items: center;
      padding: 12px 0;
      border-bottom: 1px solid var(--b);
    }}
    .setting-row:last-child {{ border-bottom: none; }}
    .setting-info {{ display: flex; flex-direction: column; gap: 4px; }}
    .setting-label {{ font-size: 14px; font-weight: 500; }}
    .setting-subtext {{ font-size: 12px; color: var(--muted); }}
    .btn {{
      padding: 7px 14px;
      border-radius: 6px;
      font-size: 13px;
      font-weight: 500;
      cursor: pointer;
      border: 1px solid var(--b);
      background: var(--s2);
      color: var(--fg);
    }}
    .btn:hover {{ border-color: var(--accent); }}
    .btn-primary {{
      background: #3B82F6;
      border-color: #3B82F6;
      color: #fff;
    }}
    .select {{
      background: var(--si);
      border: 1px solid var(--b);
      color: var(--fg);
      padding: 6px 12px;
      border-radius: 6px;
      font-size: 13px;
    }}
  </style>
</head>
<body>
  <aside class="sidebar">
    <div class="sidebar-header">
      <svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="#C7A6FF" stroke-width="2"><path d="M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z"/></svg>
      <span>{settings_title}</span>
    </div>
    <a href="#general" class="nav-link active">{nav_general}</a>
    <a href="#privacy" class="nav-link">{nav_privacy}</a>
    <a href="#appearance" class="nav-link">{nav_appearance}</a>
    <a href="moonlight://extensions" class="nav-link">{nav_extensions}</a>
    <a href="#downloads" class="nav-link">{nav_downloads}</a>
    <a href="#about" class="nav-link">{nav_about}</a>
  </aside>
  <main class="main-content">
    <div class="section-card" id="general">
      <h2 class="section-title">{nav_general}</h2>
      <div class="setting-row">
        <div class="setting-info">
          <span class="setting-label">Default search engine</span>
          <span class="setting-subtext">Used when typing search queries in the omnibox</span>
        </div>
        <select class="select">
          <option selected>DuckDuckGo</option>
          <option>Google</option>
          <option>Bing</option>
        </select>
      </div>
      <div class="setting-row">
        <div class="setting-info">
          <span class="setting-label">On startup</span>
          <span class="setting-subtext">Choose what page opens when Moonlight starts</span>
        </div>
        <select class="select">
          <option selected>Open the New Tab page</option>
          <option>Continue where you left off</option>
        </select>
      </div>
    </div>

    <div class="section-card" id="privacy">
      <h2 class="section-title">{nav_privacy}</h2>
      <div class="setting-row">
        <div class="setting-info">
          <span class="setting-label">Built-in tracker blocker</span>
          <span class="setting-subtext">Blocks known tracking scripts, ads, and fingerprinting domains</span>
        </div>
        <span style="color: var(--success); font-weight: 600; font-size: 13px;">Active</span>
      </div>
      <div class="setting-row">
        <div class="setting-info">
          <span class="setting-label">Clear browsing data</span>
          <span class="setting-subtext">Clear history, cache, cookies, and local data</span>
        </div>
        <a class="btn" href="moonlight://history">Manage history</a>
      </div>
    </div>

    <div class="section-card" id="about">
      <h2 class="section-title">{nav_about}</h2>
      <div class="setting-row">
        <div class="setting-info">
          <span class="setting-label">Moonlight 0.1.0-alpha</span>
          <span class="setting-subtext">Powered by Servo (0.1.x) · Manifest V3 Runtime · MPL-2.0</span>
        </div>
        <button class="btn btn-primary">Check for updates</button>
      </div>
    </div>
  </main>
</body>
</html>"##
    )
}

fn render_extensions_html() -> String {
    let title = ml_i18n::text("extensions-title");
    let subtitle = ml_i18n::text("extensions-subtitle");
    let cws_btn = ml_i18n::text("extensions-cws-btn");
    let dev_mode = ml_i18n::text("extensions-dev-mode");

    format!(
        r##"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>{title} - Moonlight</title>
  <style>
    :root {{
      --bg: #0E1117;
      --s1: #161A23;
      --s2: #262C3D;
      --b: #2A3142;
      --fg: #E6E9F2;
      --muted: #94A3B8;
      --accent: #8FB3FF;
      --success: #4ADE80;
    }}
    * {{ box-sizing: border-box; margin: 0; padding: 0; }}
    body {{
      background: var(--bg);
      color: var(--fg);
      font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
      padding: 36px 48px;
      max-width: 960px;
      margin: 0 auto;
    }}
    .header {{
      display: flex;
      justify-content: space-between;
      align-items: center;
      margin-bottom: 28px;
    }}
    .title-group h1 {{ font-size: 24px; font-weight: 600; }}
    .title-group .sub {{ font-size: 13px; color: var(--muted); margin-top: 2px; }}
    .actions {{ display: flex; align-items: center; gap: 12px; }}
    .btn {{
      padding: 8px 16px;
      border-radius: 6px;
      font-size: 13px;
      font-weight: 500;
      text-decoration: none;
      border: 1px solid var(--b);
      background: var(--s2);
      color: var(--fg);
      cursor: pointer;
    }}
    .btn-primary {{
      background: #3B82F6;
      border-color: #3B82F6;
      color: #fff;
    }}
    .card-grid {{
      display: grid;
      grid-template-columns: 1fr 1fr;
      gap: 16px;
    }}
    .ext-card {{
      background: var(--s1);
      border: 1px solid var(--b);
      border-radius: 12px;
      padding: 20px;
      display: flex;
      flex-direction: column;
      gap: 12px;
    }}
    .ext-top {{ display: flex; justify-content: space-between; align-items: flex-start; }}
    .ext-name {{ font-size: 16px; font-weight: 600; }}
    .ext-meta {{ font-size: 12px; color: var(--muted); margin-top: 4px; }}
    .badge-compat {{
      background: rgba(74, 222, 128, 0.15);
      border: 1px solid var(--success);
      color: var(--success);
      padding: 2px 8px;
      border-radius: 9999px;
      font-size: 11px;
      font-weight: 500;
    }}
    .ext-desc {{ font-size: 13px; color: var(--muted); line-height: 1.4; }}
  </style>
</head>
<body>
  <div class="header">
    <div class="title-group">
      <h1>{title}</h1>
      <div class="sub">{subtitle}</div>
    </div>
    <div class="actions">
      <a class="btn btn-primary" href="https://chromewebstore.google.com/">{cws_btn}</a>
      <button class="btn">Install .crx file</button>
      <span style="font-size: 13px; color: var(--muted);">{dev_mode}</span>
    </div>
  </div>

  <div class="card-grid">
    <div class="ext-card">
      <div class="ext-top">
        <div>
          <div class="ext-name">uBlock Origin Lite</div>
          <div class="ext-meta">2026.11.1 · 12 MB · All sites</div>
        </div>
        <span class="badge-compat">Full compatibility</span>
      </div>
      <div class="ext-desc">Fast, lightweight, permission-less declarative content blocker for Manifest V3.</div>
    </div>

    <div class="ext-card">
      <div class="ext-top">
        <div>
          <div class="ext-name">Bitwarden</div>
          <div class="ext-meta">2026.10.0 · 24 MB · All sites</div>
        </div>
        <span class="badge-compat">Full compatibility</span>
      </div>
      <div class="ext-desc">Secure open-source password manager for your browser and credentials.</div>
    </div>

    <div class="ext-card">
      <div class="ext-top">
        <div>
          <div class="ext-name">Dark Reader</div>
          <div class="ext-meta">4.9.96 · 18 MB · All sites</div>
        </div>
        <span class="badge-compat">Full compatibility</span>
      </div>
      <div class="ext-desc">Dark mode for every website. Invert brightness and protect your eyes.</div>
    </div>

    <div class="ext-card">
      <div class="ext-top">
        <div>
          <div class="ext-name">Vimium</div>
          <div class="ext-meta">2.1.2 · 8 MB · All sites</div>
        </div>
        <span class="badge-compat">Full compatibility</span>
      </div>
      <div class="ext-desc">The Hacker's Browser. Keyboard-only navigation and tabs control.</div>
    </div>
  </div>
</body>
</html>"##
    )
}

fn render_history_html() -> String {
    let title = ml_i18n::text("history-title");
    let clear_btn = ml_i18n::text("history-clear-btn");
    let search_placeholder = ml_i18n::text("history-search-placeholder");

    format!(
        r##"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>{title} - Moonlight</title>
  <style>
    :root {{
      --bg: #0E1117;
      --s1: #161A23;
      --s2: #262C3D;
      --si: #2C3343;
      --b: #2A3142;
      --fg: #E6E9F2;
      --muted: #94A3B8;
      --accent: #8FB3FF;
      --danger: #EF4444;
    }}
    * {{ box-sizing: border-box; margin: 0; padding: 0; }}
    body {{
      background: var(--bg);
      color: var(--fg);
      font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
      padding: 36px 48px;
      max-width: 860px;
      margin: 0 auto;
    }}
    .header {{
      display: flex;
      justify-content: space-between;
      align-items: center;
      margin-bottom: 28px;
    }}
    .header h1 {{ font-size: 24px; font-weight: 600; }}
    .actions {{ display: flex; gap: 12px; }}
    .search-box {{
      background: var(--si);
      border: 1px solid var(--b);
      border-radius: 8px;
      padding: 8px 14px;
      color: var(--fg);
      font-size: 13px;
      width: 260px;
    }}
    .btn-danger {{
      background: rgba(239, 68, 68, 0.15);
      border: 1px solid var(--danger);
      color: var(--danger);
      padding: 8px 14px;
      border-radius: 8px;
      font-size: 13px;
      cursor: pointer;
    }}
    .history-group {{
      margin-bottom: 24px;
    }}
    .group-header {{
      font-size: 13px;
      font-weight: 600;
      color: var(--muted);
      text-transform: uppercase;
      letter-spacing: 0.05em;
      margin-bottom: 12px;
    }}
    .history-card {{
      background: var(--s1);
      border: 1px solid var(--b);
      border-radius: 10px;
      overflow: hidden;
    }}
    .history-item {{
      display: flex;
      justify-content: space-between;
      align-items: center;
      padding: 12px 18px;
      border-bottom: 1px solid var(--b);
      text-decoration: none;
      color: inherit;
    }}
    .history-item:last-child {{ border-bottom: none; }}
    .history-item:hover {{ background: var(--s2); }}
    .item-main {{ display: flex; align-items: center; gap: 12px; }}
    .item-title {{ font-size: 14px; font-weight: 500; color: var(--fg); }}
    .item-url {{ font-size: 12px; color: var(--muted); }}
    .item-time {{ font-size: 12px; color: var(--muted); }}
  </style>
</head>
<body>
  <div class="header">
    <h1>{title}</h1>
    <div class="actions">
      <input type="text" class="search-box" placeholder="{search_placeholder}" />
      <button class="btn-danger">{clear_btn}</button>
    </div>
  </div>

  <div class="history-group">
    <div class="group-header">Recent sessions</div>
    <div class="history-card">
      <a class="history-item" href="https://servo.org/">
        <div class="item-main">
          <span class="item-title">Servo: The embeddable, lightweight browser engine</span>
          <span class="item-url">servo.org</span>
        </div>
        <span class="item-time">Just now</span>
      </a>
      <a class="history-item" href="https://rust-lang.org/">
        <div class="item-main">
          <span class="item-title">Rust Programming Language</span>
          <span class="item-url">rust-lang.org</span>
        </div>
        <span class="item-time">14:10</span>
      </a>
      <a class="history-item" href="https://github.com/kexlyu24/moonlight">
        <div class="item-main">
          <span class="item-title">kexlyu24/moonlight: A lightweight desktop web browser</span>
          <span class="item-url">github.com</span>
        </div>
        <span class="item-time">11:05</span>
      </a>
    </div>
  </div>
</body>
</html>"##
    )
}

fn render_bookmarks_html() -> String {
    let title = ml_i18n::text("bookmarks-title");
    let add_btn = ml_i18n::text("bookmarks-add-btn");
    let search_placeholder = ml_i18n::text("bookmarks-search-placeholder");

    format!(
        r##"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>{title} - Moonlight</title>
  <style>
    :root {{
      --bg: #0E1117;
      --s1: #161A23;
      --s2: #262C3D;
      --si: #2C3343;
      --b: #2A3142;
      --fg: #E6E9F2;
      --muted: #94A3B8;
      --accent: #8FB3FF;
    }}
    * {{ box-sizing: border-box; margin: 0; padding: 0; }}
    body {{
      background: var(--bg);
      color: var(--fg);
      font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
      padding: 36px 48px;
      max-width: 860px;
      margin: 0 auto;
    }}
    .header {{
      display: flex;
      justify-content: space-between;
      align-items: center;
      margin-bottom: 28px;
    }}
    .header h1 {{ font-size: 24px; font-weight: 600; }}
    .actions {{ display: flex; gap: 12px; }}
    .search-box {{
      background: var(--si);
      border: 1px solid var(--b);
      border-radius: 8px;
      padding: 8px 14px;
      color: var(--fg);
      font-size: 13px;
      width: 240px;
    }}
    .btn-primary {{
      background: #3B82F6;
      border: 1px solid #3B82F6;
      color: #fff;
      padding: 8px 16px;
      border-radius: 8px;
      font-size: 13px;
      font-weight: 500;
      cursor: pointer;
    }}
    .card-list {{
      background: var(--s1);
      border: 1px solid var(--b);
      border-radius: 12px;
      overflow: hidden;
    }}
    .bookmark-row {{
      display: flex;
      justify-content: space-between;
      align-items: center;
      padding: 14px 20px;
      border-bottom: 1px solid var(--b);
      text-decoration: none;
      color: inherit;
    }}
    .bookmark-row:last-child {{ border-bottom: none; }}
    .bookmark-row:hover {{ background: var(--s2); }}
    .bm-info {{ display: flex; flex-direction: column; gap: 4px; }}
    .bm-title {{ font-size: 14px; font-weight: 500; color: var(--fg); }}
    .bm-url {{ font-size: 12px; color: var(--muted); }}
  </style>
</head>
<body>
  <div class="header">
    <h1>{title}</h1>
    <div class="actions">
      <input type="text" class="search-box" placeholder="{search_placeholder}" />
      <button class="btn-primary">{add_btn}</button>
    </div>
  </div>

  <div class="card-list">
    <a class="bookmark-row" href="https://github.com/">
      <div class="bm-info">
        <span class="bm-title">GitHub</span>
        <span class="bm-url">https://github.com/</span>
      </div>
    </a>
    <a class="bookmark-row" href="https://docs.rs/">
      <div class="bm-info">
        <span class="bm-title">docs.rs</span>
        <span class="bm-url">https://docs.rs/</span>
      </div>
    </a>
    <a class="bookmark-row" href="https://stackoverflow.com/">
      <div class="bm-info">
        <span class="bm-title">Stack Overflow</span>
        <span class="bm-url">https://stackoverflow.com/</span>
      </div>
    </a>
    <a class="bookmark-row" href="https://developer.mozilla.org/">
      <div class="bm-info">
        <span class="bm-title">MDN Web Docs</span>
        <span class="bm-url">https://developer.mozilla.org/</span>
      </div>
    </a>
  </div>
</body>
</html>"##
    )
}

fn render_downloads_html() -> String {
    let title = ml_i18n::text("downloads-title");
    let clear_btn = ml_i18n::text("downloads-clear-btn");
    let search_placeholder = ml_i18n::text("downloads-search-placeholder");

    format!(
        r##"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>{title} - Moonlight</title>
  <style>
    :root {{
      --bg: #0E1117;
      --s1: #161A23;
      --s2: #262C3D;
      --si: #2C3343;
      --b: #2A3142;
      --fg: #E6E9F2;
      --muted: #94A3B8;
      --success: #4ADE80;
    }}
    * {{ box-sizing: border-box; margin: 0; padding: 0; }}
    body {{
      background: var(--bg);
      color: var(--fg);
      font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
      padding: 36px 48px;
      max-width: 860px;
      margin: 0 auto;
    }}
    .header {{
      display: flex;
      justify-content: space-between;
      align-items: center;
      margin-bottom: 28px;
    }}
    .header h1 {{ font-size: 24px; font-weight: 600; }}
    .actions {{ display: flex; gap: 12px; }}
    .search-box {{
      background: var(--si);
      border: 1px solid var(--b);
      border-radius: 8px;
      padding: 8px 14px;
      color: var(--fg);
      font-size: 13px;
      width: 240px;
    }}
    .btn {{
      padding: 8px 16px;
      border-radius: 8px;
      font-size: 13px;
      cursor: pointer;
      background: var(--s2);
      border: 1px solid var(--b);
      color: var(--fg);
    }}
    .card-list {{
      background: var(--s1);
      border: 1px solid var(--b);
      border-radius: 12px;
      overflow: hidden;
    }}
    .download-row {{
      display: flex;
      justify-content: space-between;
      align-items: center;
      padding: 16px 20px;
      border-bottom: 1px solid var(--b);
    }}
    .download-row:last-child {{ border-bottom: none; }}
    .dl-info {{ display: flex; flex-direction: column; gap: 4px; }}
    .dl-name {{ font-size: 14px; font-weight: 600; color: var(--fg); }}
    .dl-meta {{ font-size: 12px; color: var(--muted); }}
    .dl-status {{ font-size: 12px; color: var(--success); font-weight: 500; }}
  </style>
</head>
<body>
  <div class="header">
    <h1>{title}</h1>
    <div class="actions">
      <input type="text" class="search-box" placeholder="{search_placeholder}" />
      <button class="btn">{clear_btn}</button>
    </div>
  </div>

  <div class="card-list">
    <div class="download-row">
      <div class="dl-info">
        <span class="dl-name">moonlight-v0.1.0-win64.zip</span>
        <span class="dl-meta">14.2 MB · github.com</span>
      </div>
      <span class="dl-status">Completed</span>
    </div>
    <div class="download-row">
      <div class="dl-info">
        <span class="dl-name">ublock-origin-lite-2026.11.crx</span>
        <span class="dl-meta">4.2 MB · chromewebstore.google.com</span>
      </div>
      <span class="dl-status">Completed</span>
    </div>
  </div>
</body>
</html>"##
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
    fn test_render_all_internal_pages() {
        let settings = render_internal_page(&InternalPage::Settings);
        assert_eq!(settings.status, 200);
        assert!(settings.body.contains("Settings"));
        assert!(settings.body.contains("Default search engine"));

        let extensions = render_internal_page(&InternalPage::Extensions);
        assert_eq!(extensions.status, 200);
        assert!(extensions.body.contains("Extensions"));
        assert!(extensions.body.contains("uBlock Origin Lite"));
        assert!(extensions.body.contains("Bitwarden"));

        let history = render_internal_page(&InternalPage::History);
        assert_eq!(history.status, 200);
        assert!(history.body.contains("History"));
        assert!(history.body.contains("Clear browsing data"));

        let bookmarks = render_internal_page(&InternalPage::Bookmarks);
        assert_eq!(bookmarks.status, 200);
        assert!(bookmarks.body.contains("Bookmarks"));
        assert!(bookmarks.body.contains("Add bookmark"));

        let downloads = render_internal_page(&InternalPage::Downloads);
        assert_eq!(downloads.status, 200);
        assert!(downloads.body.contains("Downloads"));
        assert!(downloads.body.contains("moonlight-v0.1.0-win64.zip"));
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
