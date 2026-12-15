//! Shared Cap-inspired HTML chrome for browser-facing pages.

pub fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// Cap-style open-ring mark (inline SVG).
pub const LOGO_SVG: &str = r##"<svg class="logo-mark" viewBox="0 0 32 32" width="36" height="36" aria-hidden="true" fill="none">
  <circle cx="16" cy="16" r="12.5" stroke="currentColor" stroke-width="4.5" stroke-linecap="round" stroke-dasharray="58 22" transform="rotate(-48 16 16)"/>
</svg>"##;

/// Base document head bits + design tokens shared by all pages.
pub fn head(title: &str, extra_css: &str) -> String {
    format!(
        r##"<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1.0" />
<title>{title}</title>
<style>
  :root {{
    color-scheme: light;
    --bg: #f5f5f5;
    --bg-elevated: #ffffff;
    --bg-muted: #f0f0f0;
    --ink: #1a1a1a;
    --ink-soft: #5c5c5c;
    --ink-faint: #8a8a8a;
    --line: #e6e6e6;
    --line-strong: #d4d4d4;
    --brand: #3b82f6;
    --brand-soft: #eff6ff;
    --danger: #dc2626;
    --danger-bg: #fef2f2;
    --danger-line: #fecaca;
    --radius: 16px;
    --radius-sm: 10px;
    --shadow: 0 1px 2px rgba(0,0,0,0.04), 0 8px 24px rgba(0,0,0,0.06);
    --shadow-lg: 0 2px 4px rgba(0,0,0,0.04), 0 24px 48px rgba(0,0,0,0.08);
    --font: "Inter", ui-sans-serif, system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
  }}
  * {{ box-sizing: border-box; }}
  html, body {{ margin: 0; min-height: 100%; }}
  body {{
    font-family: var(--font);
    background: var(--bg);
    color: var(--ink);
    -webkit-font-smoothing: antialiased;
    text-rendering: optimizeLegibility;
  }}
  a {{ color: var(--brand); text-decoration: none; }}
  a:hover {{ text-decoration: underline; }}
  .logo-mark {{ color: var(--brand); display: block; }}
  {extra_css}
</style>
<link rel="preconnect" href="https://fonts.googleapis.com" />
<link rel="preconnect" href="https://fonts.gstatic.com" crossorigin />
<link href="https://fonts.googleapis.com/css2?family=Inter:wght@400;500;600;700&display=swap" rel="stylesheet" />"##,
        title = html_escape(title),
        extra_css = extra_css,
    )
}

/// Centered sign-in card used by the Desktop and CLI sign-in pages.
pub const AUTH_CARD_CSS: &str = r##"
  body {
    display: grid;
    place-items: center;
    padding: 24px;
    min-height: 100vh;
  }
  .card {
    width: min(400px, 100%);
    padding: 40px 32px 32px;
    border-radius: 20px;
    background: var(--bg-muted);
    border: 1px solid var(--line);
    box-shadow: var(--shadow);
    text-align: center;
  }
  .brand {
    display: grid;
    place-items: center;
    gap: 14px;
    margin-bottom: 28px;
  }
  .brand .logo-mark { width: 40px; height: 40px; }
  h1 {
    margin: 0;
    font-size: 22px;
    font-weight: 700;
    letter-spacing: -0.02em;
    color: var(--ink);
  }
  .subtitle {
    margin: 6px 0 0;
    color: var(--ink-soft);
    font-size: 14px;
    line-height: 1.5;
  }
  form { text-align: left; }
  .field {
    display: grid;
    gap: 6px;
    margin-bottom: 12px;
  }
  .field span {
    font-size: 13px;
    font-weight: 500;
    color: var(--ink-soft);
  }
  input {
    width: 100%;
    padding: 12px 14px;
    border-radius: var(--radius-sm);
    border: 1px solid var(--line-strong);
    background: var(--bg-elevated);
    color: var(--ink);
    font: inherit;
    font-size: 15px;
    outline: none;
    transition: border-color .15s ease, box-shadow .15s ease;
  }
  input::placeholder { color: var(--ink-faint); }
  input:focus {
    border-color: var(--brand);
    box-shadow: 0 0 0 3px var(--brand-soft);
  }
  button {
    width: 100%;
    margin-top: 4px;
    padding: 12px 16px;
    border: 0;
    border-radius: var(--radius-sm);
    background: var(--ink);
    color: #fff;
    font: inherit;
    font-size: 15px;
    font-weight: 600;
    cursor: pointer;
    transition: background .15s ease, transform .06s ease;
  }
  button:hover { background: #000; }
  button:active { transform: translateY(1px); }
  .switch {
    margin: 18px 0 0;
    font-size: 13px;
    color: var(--ink-soft);
    text-align: center;
  }
  .hidden { display: none; }
  .error {
    background: var(--danger-bg);
    border: 1px solid var(--danger-line);
    color: var(--danger);
    padding: 10px 12px;
    border-radius: var(--radius-sm);
    font-size: 13px;
    margin-bottom: 16px;
    text-align: left;
  }
"##;
