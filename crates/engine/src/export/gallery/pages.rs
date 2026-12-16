//! Original templates and stylesheet for the static gallery. A page per photo keeps links
//! bookmarkable and keyboard navigation available even when scripts are disabled.

use super::{Labels, PhotoText};

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

fn start(labels: &Labels, title: &str) -> String {
    let language = escape(&labels.language);
    let title = escape(title);
    format!(
        r#"<!doctype html>
<html lang="{language}"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title}</title><link rel="stylesheet" href="gallery.css">
</head><body><main>
"#
    )
}

pub(super) fn index(labels: &Labels, title: &str, description: &str) -> String {
    let mut html = start(labels, title);
    html.push_str(&format!("<header><h1>{}</h1>", escape(title)));
    if !description.is_empty() {
        html.push_str(&format!("<p dir=\"auto\">{}</p>", escape(description)));
    }
    html.push_str("</header><ol class=\"grid\">\n");
    html
}

pub(super) fn tile(n: usize, title: &str) -> String {
    let title = escape(title);
    format!(
        r#"<li><a href="photo-{n}.html"><img loading="lazy" src="thumb-{n}.jpg" alt=""><bdi>{title}</bdi></a></li>
"#
    )
}

pub(super) fn photo(labels: &Labels, gallery: &str, text: &PhotoText, file: &str, n: usize, total: usize, download: bool) -> String {
    let mut html = start(labels, &format!("{} · {gallery}", text.title));
    let title = escape(&text.title);
    let gallery = escape(gallery);
    html.push_str(&format!(r#"<nav aria-label="{gallery}"><a href="index.html"><bdi>{gallery}</bdi></a><span>{n} / {total}</span>"#));
    if n > 1 {
        html.push_str(&format!(r#"<a rel="prev" href="photo-{}.html">{}</a>"#, n - 1, escape(&labels.previous)));
    }
    if n < total {
        html.push_str(&format!(r#"<a rel="next" href="photo-{}.html">{}</a>"#, n + 1, escape(&labels.next)));
    }
    html.push_str(&format!(r#"</nav><img class="photo" src="{file}" alt="{title}"><h1 dir="auto">{title}</h1>"#));
    if !text.caption.is_empty() {
        html.push_str(&format!("<p dir=\"auto\">{}</p>", escape(&text.caption)));
    }
    if !text.keywords.is_empty() {
        html.push_str(&format!("<p class=\"keywords\">{} · <bdi>{}</bdi></p>", escape(&labels.keywords), escape(&text.keywords)));
    }
    if download {
        html.push_str(&format!(r#"<a class="download" href="{file}" download>{}</a>"#, escape(&labels.download)));
    }
    html.push_str("</main></body></html>\n");
    html
}

pub(super) const STYLE: &str = r#"
* { box-sizing: border-box }
body { margin: 0; background: #171819; color: #fafafa; font: 1rem/1.55 system-ui, sans-serif }
main { max-width: 100rem; margin: auto; padding: clamp(1rem, 3vw, 3rem); overflow-wrap: anywhere }
header { margin: 2rem 0 3rem }
h1 { margin: 1.4rem 0 .4rem; font-size: clamp(1.45rem, 3vw, 2.5rem); line-height: 1.2; font-weight: 500 }
p { max-width: 68ch; margin: .5rem 0 1.5rem; white-space: pre-line }
ol { list-style: none; padding: 0 }
.grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(min(100%, 15rem), 1fr)); gap: 2rem 1rem }
a { display: block; color: inherit; text-underline-offset: .25em }
a:focus-visible { outline: .2rem solid #ffdc72; outline-offset: .25rem }
a:hover { color: #ffdc72 }
img { display: block; max-width: 100%; margin: auto; object-fit: contain }
.grid img { width: 100%; aspect-ratio: 4 / 3; background: #101112; margin-bottom: .65rem }
nav { display: flex; align-items: baseline; flex-wrap: wrap; gap: .5rem 1.5rem; margin-bottom: 1rem }
nav a { padding-block: .6rem }
nav a:first-child { margin-right: auto }
.photo { max-height: 75vh }
.keywords, nav span { color: #c9cacc }
.download { width: fit-content; padding: .6rem 1rem; border: 1px solid; margin-top: 1rem }
"#;
