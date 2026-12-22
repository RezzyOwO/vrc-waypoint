//! The public invite landing page and its link-preview (Open Graph) tags. Shows only the hub
//! name, owner name and member count.

use vrcwaypoint_shared::rules::{format_invite_code, normalize_invite_code};
use worker::*;

use crate::hubs;
use crate::util::*;
use crate::Ctx;

const LOGO: &str = include_str!("../assets/logo.svg");
const OG_PNG: &[u8] = include_bytes!("../assets/og.png");
const ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");

/// The legal pages that count, also for invite pages of the dev server.
const OFFICIAL: &str = "https://waypoint.rezzyowo.net";

const PRIVACY: &str = include_str!("../assets/legal/privacy.html");
const PRIVACY_DE: &str = include_str!("../assets/legal/privacy.de.html");
const TERMS: &str = include_str!("../assets/legal/terms.html");
const TERMS_DE: &str = include_str!("../assets/legal/terms.de.html");
const IMPRINT: &str = include_str!("../assets/legal/imprint.html");
const IMPRINT_DE: &str = include_str!("../assets/legal/imprint.de.html");

const STYLE: &str = r#"
:root{color-scheme:dark;--bg:#121214;--panel:#1d1d20;--line:#2e2e32;--text:#ededf0;--mute:#9a9aa3;--accent:#f5f7ff;--ease:cubic-bezier(.22,1,.36,1)}
*{box-sizing:border-box}
html,body{margin:0;min-height:100%}
body{min-height:100vh;display:grid;place-items:center;padding:24px;background:var(--bg);color:var(--text);
font:400 16px/1.5 Inter,system-ui,-apple-system,"Segoe UI",sans-serif;-webkit-font-smoothing:antialiased}
.wrap{width:100%;max-width:440px;display:grid;gap:20px;animation:in .4s var(--ease) backwards}
@keyframes in{from{opacity:0;transform:translateY(8px)}}
@media(prefers-reduced-motion:reduce){.wrap{animation:none}}
.brand{display:flex;align-items:center;gap:10px;color:var(--mute);font-size:14px;font-weight:500}
.brand .mark{width:28px;height:28px;border-radius:8px;background:var(--panel);border:1px solid var(--line);display:grid;place-items:center;color:var(--accent)}
.brand svg{width:18px;height:18px;display:block}
.card{background:var(--panel);border:1px solid var(--line);border-radius:16px;padding:28px}
.eyebrow{margin:0;color:var(--mute);font-size:14px}
h1{margin:6px 0 0;font-size:28px;line-height:1.2;font-weight:500;overflow-wrap:anywhere}
.meta{display:flex;flex-wrap:wrap;gap:6px 18px;margin:16px 0 0;padding:0;list-style:none;color:var(--mute);font-size:14px}
.meta li{display:flex;align-items:center;gap:6px;min-width:0}
.meta span{overflow-wrap:anywhere}
.ic{width:16px;height:16px;flex:none;stroke:currentColor;fill:none;stroke-width:1.6;stroke-linecap:round;stroke-linejoin:round}
.btn{display:flex;align-items:center;justify-content:center;gap:8px;margin-top:24px;height:44px;border-radius:10px;background:var(--accent);
color:#14151a;font-weight:500;text-decoration:none;transition:filter .16s var(--ease),transform .16s var(--ease)}
.btn:hover{filter:brightness(1.08)}.btn:active{transform:translateY(1px)}
.btn:focus-visible,.ghost:focus-visible{outline:2px solid var(--accent);outline-offset:2px}
.code{margin-top:20px;border:1px solid var(--line);border-radius:12px;padding:14px 16px;display:flex;align-items:center;justify-content:space-between;gap:12px;background:#18181a}
.code small{display:block;color:var(--mute);font-size:13px}
.code b{font:500 22px/1.3 ui-monospace,SFMono-Regular,Consolas,monospace;letter-spacing:.08em;color:var(--text);user-select:all}
.code .ic{width:20px;height:20px;color:var(--mute)}
.steps{margin:24px 0 0;padding:0;list-style:none;display:grid;gap:12px;color:var(--mute);font-size:14px}
.steps li{display:flex;gap:12px;align-items:flex-start}
.steps i{flex:none;width:22px;height:22px;border-radius:50%;border:1px solid var(--line);display:grid;place-items:center;font-style:normal;font-size:12px;color:var(--text)}
.steps b{color:var(--text);font-weight:500}
.foot{text-align:center;color:#5d6577;font-size:13px;margin:0}
.msg h1{font-size:24px}.msg p{color:var(--mute);margin:10px 0 0}
.steps a{color:var(--text)}
.foot a{color:inherit;text-underline-offset:3px}
"#;

/// Only for the legal pages: header with tabs, contents next to the text, print.
const LEGAL_STYLE: &str = r##"
html{scroll-behavior:smooth;scroll-padding-top:88px}
body{display:block;place-items:normal;padding:0}
.top{position:sticky;top:0;z-index:1;background:var(--bg);border-bottom:1px solid var(--line)}
.bar{max-width:1040px;margin:0 auto;padding:12px 24px;display:flex;flex-wrap:wrap;align-items:center;gap:8px 16px}
.bar .brand{color:var(--text)}
.tabs{display:flex;gap:4px;margin-left:auto}
.tabs a,.lang a{display:flex;align-items:center;height:36px;padding:0 12px;border-radius:8px;color:var(--mute);font-size:14px;text-decoration:none;
transition:background .16s var(--ease),color .16s var(--ease)}
.tabs a:hover,.lang a:hover{color:var(--text);background:var(--panel)}
.tabs a[aria-current]{color:var(--text);background:var(--panel);font-weight:500}
.lang{display:flex;padding-left:12px;border-left:1px solid var(--line)}
.lang a{padding:0 8px}
.lang a[aria-current]{color:var(--text);font-weight:500}
.page{max-width:1040px;margin:0 auto;padding:40px 24px 48px;display:grid;grid-template-columns:208px minmax(0,1fr);gap:48px;animation:in .4s var(--ease) backwards}
.toc{position:sticky;top:104px;align-self:start;max-height:calc(100vh - 128px);overflow-y:auto;font-size:14px}
.toc p{margin:0 0 8px;color:var(--text);font-weight:500}
.toc ol{margin:0;padding:0;list-style:none;border-left:1px solid var(--line)}
.toc a{display:block;margin-left:-1px;padding:5px 0 5px 14px;border-left:1px solid transparent;color:var(--mute);line-height:1.4;text-decoration:none;
transition:color .16s var(--ease),border-color .16s var(--ease)}
.toc a:hover{color:var(--text);border-color:var(--accent)}
.toc.small{display:none}
.legal{max-width:720px;counter-reset:s}
.legal h1{margin:0;font-size:clamp(26px,7vw,34px)}
.legal .date{margin:0 0 8px;color:var(--mute);font-size:14px}
.legal .lead{margin:12px 0 0;color:var(--mute);font-size:17px}
.legal h2{margin:40px 0 0;font-size:19px;line-height:1.35;font-weight:500}
.legal h2[id]::before{counter-increment:s;content:counter(s) ". ";color:var(--mute)}
.legal p,.legal li{color:#b9b9c1;font-size:15px;line-height:1.6;overflow-wrap:anywhere}
.legal p{margin:12px 0 0}
.legal ul{margin:12px 0 0;padding-left:18px;display:grid;gap:8px}
.legal li::marker{color:#5d6577}
.legal b,.legal i{color:var(--text);font-weight:500}
.legal a{color:var(--text);text-underline-offset:3px;text-decoration-color:#5d6577}
.legal a:hover{text-decoration-color:currentColor}
.page a:focus-visible,.bar a:focus-visible,.page summary:focus-visible{outline:2px solid var(--accent);outline-offset:2px;border-radius:4px}
.legal address{margin-top:12px;padding:16px 20px;width:fit-content;max-width:100%;border:1px solid var(--line);border-radius:12px;background:var(--panel);font-style:normal;font-size:15px;line-height:1.7}
.legal .short,.legal .warn{margin-top:24px;padding:20px 24px;border:1px solid var(--line);border-radius:16px;background:var(--panel)}
.legal .warn{margin-top:16px;border-radius:12px;padding:16px 20px;border-left:3px solid var(--accent)}
.legal .warn p{margin:0}
.legal .short .k{margin:0;font-size:15px}
.legal .short ul{padding:0;list-style:none;grid-template-columns:repeat(auto-fit,minmax(240px,1fr));gap:12px 24px}
.legal .short b{display:block}
.legal .short li{font-size:14px;line-height:1.5}
.legal .short p{margin-top:16px;padding-top:12px;border-top:1px solid var(--line);color:var(--mute);font-size:13px}
.legal .tbl{margin-top:16px;border:1px solid var(--line);border-radius:12px;overflow:hidden}
.legal table{width:100%;border-collapse:collapse;font-size:14px;line-height:1.5;color:#b9b9c1}
.legal th{text-align:left;font-weight:500;color:var(--text);background:var(--panel)}
.legal th,.legal td{padding:12px 16px;border-bottom:1px solid var(--line);vertical-align:top}
.legal tr:last-child td{border-bottom:0}
.legal td:first-child{width:46%}
.legal code{font:13px ui-monospace,SFMono-Regular,Consolas,monospace;color:var(--text)}
.end{max-width:1040px;margin:0 auto;padding:20px 24px 32px;border-top:1px solid var(--line);color:var(--mute);font-size:13px}
@media(max-width:860px){
.top{position:static}
html{scroll-padding-top:16px}
.page{grid-template-columns:minmax(0,1fr);gap:24px;padding-top:24px}
.toc{display:none}
.toc.small{display:block;position:static;max-height:none;border:1px solid var(--line);border-radius:12px}
.toc summary{padding:12px 16px;cursor:pointer;color:var(--text);font-weight:500}
.toc.small ol{margin:0 16px 12px}
.toc.small a{padding:8px 0 8px 14px}
}
@media(max-width:560px){
.bar,.page,.end{padding-left:16px;padding-right:16px}
.tabs{order:1;width:100%;margin:0}
.tabs a{flex:1;justify-content:center;padding:0 4px}
.lang{margin-left:auto;border:0;padding:0}
.legal .short{padding:16px}
.legal thead{display:none}
.legal tr,.legal td{display:block}
.legal tr{padding:12px 16px;border-bottom:1px solid var(--line)}
.legal tr:last-child{border-bottom:0}
.legal td,.legal td:first-child{width:auto;padding:0 0 6px;border:0}
.legal td[data-k]::before{content:attr(data-k) ": ";color:var(--text)}
}
@media(prefers-reduced-motion:reduce){html{scroll-behavior:auto}.page{animation:none}}
@media print{
:root{color-scheme:light;--bg:#fff;--panel:#fff;--line:#ccc;--text:#000;--mute:#333;--accent:#000}
.top,.toc,.toc.small{display:none}
.page{display:block;padding:0}
.legal{max-width:none}
.legal p,.legal li,.legal table{color:#222}
}
"##;

const I_USERS: &str = r#"<svg class=ic viewBox="0 0 24 24"><circle cx=9 cy=8 r=3.5 /><path d="M2.5 20c.6-3.4 3.2-5.5 6.5-5.5s5.9 2.1 6.5 5.5M16 4.8a3.5 3.5 0 0 1 0 6.4M18.5 14.9c1.7.8 2.8 2.5 3 5.1"/></svg>"#;
const I_USER: &str = r#"<svg class=ic viewBox="0 0 24 24"><circle cx=12 cy=8 r=4 /><path d="M4.5 20.5c.7-4 3.7-6.5 7.5-6.5s6.8 2.5 7.5 6.5"/></svg>"#;
const I_KEY: &str = r#"<svg class=ic viewBox="0 0 24 24"><circle cx=8 cy=15 r=4 /><path d="m11 12 9-9m-3 3 3 3m-6-3 2 2"/></svg>"#;
const I_OPEN: &str = r#"<svg class=ic viewBox="0 0 24 24"><path d="M14 4h6v6M20 4l-9 9M18 14v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h5"/></svg>"#;

pub fn message(title: &str, text: &str) -> ApiResult<Response> {
    html(
        "VRC Waypoint",
        "",
        &format!(
            "<section class=\"card msg\"><h1>{}</h1><p>{}</p></section>",
            esc(title),
            esc(text)
        ),
    )
}

/// `/card/<code>.png`: the link preview image with the invite code in it. Needs no database
/// lookup, so it shows nothing but the code that is already in the URL.
pub fn card_image(name: &str) -> ApiResult<Response> {
    let code = name.strip_suffix(".png").and_then(normalize_invite_code);
    let Some(code) = code else {
        return Err(api_err(404, "not_found", "Not found."));
    };
    let mut res = Response::from_bytes(crate::card::render(&format_invite_code(&code)))?;
    let h = res.headers_mut();
    h.set("Content-Type", "image/png")?;
    h.set("Cache-Control", "public, max-age=3600")?;
    Ok(res)
}

/// Static files for the page and the link preview.
pub fn asset(name: &str) -> Option<ApiResult<Response>> {
    let (bytes, ty) = match name {
        "og.png" => (OG_PNG, "image/png"),
        "icon.png" => (ICON_PNG, "image/png"),
        _ => return None,
    };
    Some((|| {
        let mut res = Response::from_bytes(bytes.to_vec())?;
        res.headers_mut().set("Content-Type", ty)?;
        Ok(res)
    })())
}

fn html(title: &str, head: &str, body: &str) -> ApiResult<Response> {
    let doc = format!(
        "<!doctype html><html lang=en><meta charset=utf-8>\
         <meta name=viewport content=\"width=device-width,initial-scale=1\">\
         <meta name=robots content=noindex><meta name=theme-color content=\"#F5F7FF\">\
         <link rel=icon href=\"/assets/icon.png\"><title>{}</title>{head}<style>{STYLE}</style>\
         <body><div class=wrap><div class=brand><span class=mark>{LOGO}</span>VRC Waypoint</div>{body}\
         <p class=foot>Not affiliated with VRChat Inc. · <a href=\"{OFFICIAL}/privacy\">Privacy</a> · <a href=\"{OFFICIAL}/terms\">Terms</a> · <a href=\"{OFFICIAL}/imprint\">Imprint</a></p></div></body></html>",
        esc(title)
    );
    page_response(doc)
}

fn page_response(doc: String) -> ApiResult<Response> {
    let mut res = Response::from_html(doc)?;
    // no scripts and no frames; only our own images and the inline style
    res.headers_mut().set(
        "Content-Security-Policy",
        "default-src 'none'; style-src 'unsafe-inline'; img-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
    )?;
    Ok(res)
}

/// Shown on every legal page. Change it whenever one of the texts in `assets/legal` changes.
const LEGAL_DATE: &str = "22 December 2026";
const LEGAL_DATE_DE: &str = "22. Dezember 2026";

struct LegalPage {
    path: &'static str,
    tab: &'static str,
    title: &'static str,
    text: &'static str,
}

/// English and German version of each legal page, in the order of the tabs. The app opens the
/// English addresses and `/terms#vrchat`, so those have to stay.
const LEGAL: [[LegalPage; 2]; 3] = [
    [
        LegalPage {
            path: "terms",
            tab: "Terms",
            title: "Terms of use",
            text: TERMS,
        },
        LegalPage {
            path: "nutzungsbedingungen",
            tab: "Nutzung",
            title: "Nutzungsbedingungen",
            text: TERMS_DE,
        },
    ],
    [
        LegalPage {
            path: "privacy",
            tab: "Privacy",
            title: "Privacy policy",
            text: PRIVACY,
        },
        LegalPage {
            path: "datenschutz",
            tab: "Datenschutz",
            title: "Datenschutzerklärung",
            text: PRIVACY_DE,
        },
    ],
    [
        LegalPage {
            path: "imprint",
            tab: "Imprint",
            title: "Imprint",
            text: IMPRINT,
        },
        LegalPage {
            path: "impressum",
            tab: "Impressum",
            title: "Impressum",
            text: IMPRINT_DE,
        },
    ],
];

/// The numbered sections of a legal text: (`id`, title) of each `<h2 id="...">`.
fn sections(text: &str) -> Vec<(&str, &str)> {
    text.split("<h2 id=\"")
        .skip(1)
        .filter_map(|part| {
            let (id, rest) = part.split_once("\">")?;
            Some((id, rest.split_once("</h2>")?.0))
        })
        .collect()
}

/// Whether `path` is one of the legal pages.
pub fn is_legal(path: &str) -> bool {
    LEGAL.iter().flatten().any(|p| p.path == path)
}

fn legal_doc(path: &str) -> Option<String> {
    let row = LEGAL
        .iter()
        .find(|row| row.iter().any(|p| p.path == path))?;
    let l = usize::from(row[1].path == path);
    let page = &row[l];
    let (lang, updated, contents, note) = [
        (
            "en",
            format!("Last updated {LEGAL_DATE}"),
            "Contents",
            "An independent project by RezzyOwO. Not affiliated with VRChat Inc., Discord Inc. or Valve Corporation.",
        ),
        (
            "de",
            format!("Stand: {LEGAL_DATE_DE}"),
            "Inhalt",
            "Ein unabhängiges Projekt von RezzyOwO. Nicht verbunden mit VRChat Inc., Discord Inc. oder Valve Corporation.",
        ),
    ]
    .into_iter()
    .nth(l)?;
    let link = |p: &LegalPage, label: &str, attrs: &str| {
        let current = if p.path == path {
            " aria-current=page"
        } else {
            ""
        };
        format!("<a href=\"/{}\"{attrs}{current}>{label}</a>", p.path)
    };
    let tabs: String = LEGAL.iter().map(|r| link(&r[l], r[l].tab, "")).collect();
    let langs = link(&row[0], "EN", " hreflang=en lang=en title=English")
        + &link(&row[1], "DE", " hreflang=de lang=de title=Deutsch");
    let toc: String = sections(page.text)
        .iter()
        .enumerate()
        .map(|(i, (id, title))| format!("<li><a href=\"#{id}\">{}. {title}</a></li>", i + 1))
        .collect();
    // `email_off` keeps Cloudflare from hiding the address behind a script, which the page forbids
    Some(format!(
        "<!doctype html><html lang={lang}><meta charset=utf-8>\
         <meta name=viewport content=\"width=device-width,initial-scale=1\">\
         <meta name=robots content=noindex><meta name=theme-color content=\"#121214\">\
         <link rel=icon href=\"/assets/icon.png\"><title>{title} · VRC Waypoint</title>\
         <style>{STYLE}{LEGAL_STYLE}</style><body><!--email_off-->\
         <header class=top><div class=bar><div class=brand><span class=mark>{LOGO}</span>VRC Waypoint</div>\
         <nav class=tabs>{tabs}</nav><div class=lang>{langs}</div></div></header>\
         <div class=page><nav class=toc aria-label={contents}><p>{contents}</p><ol>{toc}</ol></nav>\
         <details class=\"toc small\"><summary>{contents}</summary><ol>{toc}</ol></details>\
         <main class=legal><p class=date>{updated}</p>{text}</main></div>\
         <footer class=end>{note}</footer><!--/email_off--></body></html>",
        title = page.title,
        text = page.text,
    ))
}

/// The legal pages, kept in `assets/legal`, each in English and German.
pub fn legal(path: &str) -> ApiResult<Response> {
    let Some(doc) = legal_doc(path) else {
        return Err(api_err(404, "not_found", "Not found."));
    };
    let mut res = page_response(doc)?;
    res.headers_mut()
        .set("Cache-Control", "public, max-age=300, no-transform")?;
    Ok(res)
}

fn not_found(text: &str) -> ApiResult<Response> {
    Ok(html(
        "Invite not found",
        "",
        &format!(
            "<section class=\"card msg\"><h1>Invite not found</h1><p>{}</p></section>",
            esc(text)
        ),
    )?
    .with_status(404))
}

pub async fn invite_page(ctx: &Ctx, raw: &str) -> ApiResult<Response> {
    let Some(code) = normalize_invite_code(raw) else {
        return not_found("This invite link is not valid.");
    };
    let Ok(p) = hubs::preview(ctx, &code).await else {
        return not_found("It may have expired, been used up or revoked. Ask for a new one.");
    };
    let pretty = format_invite_code(&code);
    let plural = if p.member_count == 1 { "" } else { "s" };
    let base = ctx
        .env
        .var("PUBLIC_URL")
        .map(|v| v.to_string())
        .unwrap_or_default();
    let base = base.trim_end_matches('/');
    // optional: where people without the app can get it
    let download = ctx
        .env
        .var("DOWNLOAD_URL")
        .map(|v| v.to_string())
        .ok()
        .filter(|u| u.starts_with("https://"));
    let install = match &download {
        Some(u) => format!(
            "<a href=\"{}\" rel=\"noopener noreferrer\">Install <b>VRC Waypoint</b></a> and sign in.",
            esc(u)
        ),
        None => "Install <b>VRC Waypoint</b> and sign in. The friend who invited you can tell you where to get it.".into(),
    };
    let title = format!("Join {} on VRC Waypoint", p.hub_name);
    let desc = format!(
        "Invite code {pretty} · {} member{plural} · created by {}. Open the link with the app to join.",
        p.member_count, p.owner_name
    );
    let head = format!(
        "<meta property=og:type content=website><meta property=og:site_name content=\"VRC Waypoint\">\
         <meta property=og:title content=\"{t}\"><meta property=og:description content=\"{d}\">\
         <meta property=og:url content=\"{base}/i/{c}\"><meta property=og:image content=\"{base}/card/{c}.png\">\
         <meta property=og:image:type content=image/png><meta property=og:image:width content=1200>\
         <meta property=og:image:height content=630><meta property=og:image:alt content=\"VRC Waypoint invite\">\
         <meta name=twitter:card content=summary_large_image><meta name=twitter:title content=\"{t}\">\
         <meta name=twitter:description content=\"{d}\"><meta name=twitter:image content=\"{base}/card/{c}.png\">\
         <meta name=description content=\"{d}\">",
        t = esc(&title),
        d = esc(&desc),
        c = esc(&code),
    );
    let body = format!(
        "<section class=card><p class=eyebrow>You are invited to join</p><h1>{name}</h1>\
         <ul class=meta><li>{I_USERS}<span>{n} member{plural}</span></li><li>{I_USER}<span>Created by {owner}</span></li></ul>\
         <a class=btn href=\"vrcwaypoint://join/{c}\">{I_OPEN}Open in VRC Waypoint</a>\
         <div class=code><div><small>Invite code</small><b>{pretty}</b></div>{I_KEY}</div>\
         <ul class=steps>\
         <li><i>1</i><span>Nothing happened? {install}</span></li>\
         <li><i>2</i><span>Open <b>Hubs</b>, choose <b>Join a hub</b> and enter the code above.</span></li></ul></section>",
        name = esc(&p.hub_name),
        n = p.member_count,
        owner = esc(&p.owner_name),
        c = esc(&code),
        pretty = esc(&pretty),
    );
    html(&title, &head, &body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legal_pages_match_in_both_languages() {
        for [en, de] in &LEGAL {
            let ids = |p: &LegalPage| -> Vec<String> {
                sections(p.text).iter().map(|s| s.0.to_owned()).collect()
            };
            assert!(ids(en).len() >= 5, "{}", en.path);
            assert_eq!(ids(en), ids(de), "{}", en.path);
            for p in [en, de] {
                let doc = legal_doc(p.path).unwrap();
                assert!(is_legal(p.path));
                assert!(doc.contains("RezzyOwO") && doc.contains("mailto:support@rezzyowo.net"));
                assert!(!doc.contains("{{") && !doc.contains("<script"));
                assert_eq!(p.text.matches("<h1>").count(), 1);
            }
        }
        assert!(legal_doc("i").is_none() && !is_legal("i"));
    }

    /// Links between the legal pages, and the anchors the app opens, lead somewhere.
    #[test]
    fn legal_links_work() {
        let has = |path: &str, id: &str| {
            LEGAL
                .iter()
                .flatten()
                .any(|p| p.path == path && sections(p.text).iter().any(|s| s.0 == id))
        };
        assert!(has("terms", "vrchat"));
        for p in LEGAL.iter().flatten() {
            for href in p.text.split("href=\"/").skip(1) {
                let to = href.split('"').next().unwrap();
                let (path, id) = to.split_once('#').unwrap_or((to, ""));
                assert!(is_legal(path), "{to}");
                assert!(id.is_empty() || has(path, id), "{to}");
            }
        }
    }
}
