//! `/`: what someone sees when they open WEB_URL in a browser. Confirms the
//! server is up, shows how to connect Cap Desktop and the CLI, and lists the
//! setup checks with fixes for anything that needs attention.

use axum::extract::State;
use axum::response::Html;
use std::sync::Arc;

use crate::doctor::{self, Check, Level};
use crate::routes::ui::{self, LOGO_SVG};
use crate::state::AppState;

pub async fn page(State(state): State<Arc<AppState>>) -> Html<String> {
    let config = &state.config;
    let mut checks = vec![
        doctor::database(&state.db).await,
        doctor::storage(config).await,
    ];
    checks.extend(doctor::tools(config).await);
    checks.push(doctor::web_url(config));
    checks.push(doctor::signups(config));
    Html(render(&config.web_url, &checks))
}

fn check_row(check: &Check) -> String {
    let (class, mark) = match check.level {
        Level::Ok => ("ok", "\u{2713}"),
        Level::Warn => ("warn", "!"),
        Level::Fail => ("fail", "\u{2717}"),
    };
    let fix = check
        .fix
        .as_deref()
        .map(|f| format!(r#"<p class="fix">{}</p>"#, ui::html_escape(f)))
        .unwrap_or_default();
    format!(
        r#"<li class="{class}"><span class="mark">{mark}</span><div><strong>{}</strong> <span class="summary">{}</span>{fix}</div></li>"#,
        ui::html_escape(check.name),
        ui::html_escape(&check.summary),
    )
}

pub fn render(web_url: &str, checks: &[Check]) -> String {
    let healthy = checks.iter().all(|c| c.level != Level::Fail);
    let (badge_class, badge) = if healthy {
        ("ok", "Running")
    } else {
        ("fail", "Needs attention")
    };
    let rows: String = checks.iter().map(check_row).collect();
    let url = ui::html_escape(web_url);
    let css = r##"
  body { padding: 48px 20px; }
  main { max-width: 720px; margin: 0 auto; display: grid; gap: 20px; }
  header { display: flex; align-items: center; gap: 14px; }
  header .logo-mark { width: 40px; height: 40px; }
  h1 { margin: 0; font-size: 24px; letter-spacing: -0.02em; }
  .badge { margin-left: auto; font-size: 13px; font-weight: 600; padding: 6px 12px; border-radius: 999px; }
  .badge.ok { background: #ecfdf5; color: #047857; }
  .badge.fail { background: var(--danger-bg); color: var(--danger); }
  section { background: var(--bg-elevated); border: 1px solid var(--line); border-radius: var(--radius); padding: 24px; box-shadow: var(--shadow); }
  h2 { margin: 0 0 4px; font-size: 17px; }
  .lead { margin: 0 0 16px; color: var(--ink-soft); font-size: 14px; }
  ol { margin: 0; padding-left: 20px; display: grid; gap: 8px; font-size: 15px; line-height: 1.5; }
  .copy { display: flex; gap: 8px; align-items: center; margin-top: 6px; }
  code, .url { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 13.5px; }
  .url { flex: 1; padding: 10px 12px; background: var(--bg-muted); border: 1px solid var(--line); border-radius: var(--radius-sm); overflow-x: auto; white-space: nowrap; }
  button { padding: 10px 14px; border: 0; border-radius: var(--radius-sm); background: var(--ink); color: #fff; font: inherit; font-size: 13px; font-weight: 600; cursor: pointer; }
  pre { margin: 6px 0 0; padding: 12px 14px; background: #111; color: #e5e5e5; border-radius: var(--radius-sm); overflow-x: auto; font-size: 13px; line-height: 1.6; }
  ul.checks { list-style: none; margin: 0; padding: 0; display: grid; gap: 10px; }
  ul.checks li { display: flex; gap: 12px; align-items: flex-start; font-size: 14.5px; }
  .mark { width: 22px; height: 22px; flex: none; border-radius: 50%; display: grid; place-items: center; font-size: 12px; font-weight: 700; color: #fff; }
  li.ok .mark { background: #10b981; }
  li.warn .mark { background: #f59e0b; }
  li.fail .mark { background: var(--danger); }
  .summary { color: var(--ink-soft); }
  .fix { margin: 4px 0 0; color: var(--ink-soft); font-size: 13.5px; line-height: 1.5; }
  footer { text-align: center; color: var(--ink-faint); font-size: 13px; }
"##;
    format!(
        r##"<!DOCTYPE html>
<html lang="en">
<head>
{head}
</head>
<body>
<main>
  <header>
    {logo}
    <h1>Cap server</h1>
    <span class="badge {badge_class}">{badge}</span>
  </header>

  <section>
    <h2>Connect Cap Desktop</h2>
    <p class="lead">Recordings you make in Cap upload here instead of cap.so.</p>
    <ol>
      <li>Open Cap, then <strong>Settings &rarr; General &rarr; Self-host</strong>.</li>
      <li>Paste this into <strong>Cap Server URL</strong> and click <strong>Update</strong>:
        <div class="copy"><span class="url" id="server-url">{url}</span><button type="button" onclick="navigator.clipboard.writeText(document.getElementById('server-url').textContent);this.textContent='Copied'">Copy</button></div>
      </li>
      <li>Click <strong>Sign in</strong> in Cap. Your browser opens this server's sign-in page.</li>
    </ol>
  </section>

  <section>
    <h2>Connect the Cap CLI</h2>
    <p class="lead">Upload, list and share recordings from a terminal.</p>
    <pre>export CAP_SERVER_URL={url}
cap auth login
cap upload demo.mp4</pre>
  </section>

  <section>
    <h2>Server checks</h2>
    <p class="lead">Run <code>cap-server check</code> on the host for details.</p>
    <ul class="checks">{rows}</ul>
  </section>

  <footer>cap-server {version} &middot; <a href="https://github.com/lawrence-millard/cap-rust/blob/main/docs/SETUP.md">Setup guide</a></footer>
</main>
</body>
</html>"##,
        head = ui::head("Cap server", css),
        logo = LOGO_SVG,
        version = env!("CARGO_PKG_VERSION"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(level: Level) -> Check {
        Check {
            name: "Database",
            level,
            summary: "connected".into(),
            detail: Some("secret detail".into()),
            fix: (level != Level::Ok).then(|| "Fix <it>".into()),
        }
    }

    #[test]
    fn home_shows_url_and_hides_terminal_detail() {
        let html = render("https://cap.example.com", &[check(Level::Ok)]);
        assert!(html.contains("https://cap.example.com"));
        assert!(html.contains("Running"));
        assert!(!html.contains("secret detail"));
    }

    #[test]
    fn failing_check_flags_the_page_and_escapes_fix() {
        let html = render("http://localhost:8080", &[check(Level::Fail)]);
        assert!(html.contains("Needs attention"));
        assert!(html.contains("Fix &lt;it&gt;"));
    }
}
