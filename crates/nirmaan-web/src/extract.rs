//! Turning a web page into Markdown worth reading: the main content, without
//! scripts and menus, with links that still work.

use std::sync::LazyLock;

use htmd::element_handler::Handlers;
use htmd::Element;
use regex::Regex;
use reqwest::Url;

/// Below this, a `<main>` or `<article>` is probably an empty shell.
const ENOUGH: usize = 400;

pub struct Extracted {
    pub title: Option<String>,
    pub text: String,
}

pub fn html(body: &str, base: &Url) -> Extracted {
    // ASCII lowercasing keeps every byte offset where it was.
    let lower = body.to_ascii_lowercase();
    let title = between(&lower, "<title", "</title>")
        .map(|(start, end)| unescape(body[start..end].trim()))
        .filter(|t| !t.is_empty());
    let main = region(body, &lower, "main").or_else(|| region(body, &lower, "article"));
    let mut text = match main.map(markdown) {
        Some(text) if text.len() >= ENOUGH => text,
        _ => markdown(body),
    };
    text = absolute_links(&text, base);
    Extracted { title, text }
}

/// The content of the first `<tag …>` up to the last `</tag>`.
fn region<'a>(body: &'a str, lower: &str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}");
    let start = lower.match_indices(&open).find_map(|(i, _)| {
        let next = lower.as_bytes().get(i + open.len())?;
        matches!(next, b'>' | b' ' | b'\t' | b'\n' | b'\r').then_some(i)
    })?;
    let end = lower.rfind(&format!("</{tag}>"))?;
    (end > start).then(|| &body[start..end])
}

/// The byte range inside the first element that opens with `open`.
fn between(lower: &str, open: &str, close: &str) -> Option<(usize, usize)> {
    let at = lower.find(open)?;
    let start = at + lower[at..].find('>')? + 1;
    let end = start + lower[start..].find(close)?;
    Some((start, end))
}

fn markdown(html: &str) -> String {
    static BLANK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n[ \t]*(\n[ \t]*)+\n").unwrap());
    let converter = htmd::HtmlToMarkdown::builder()
        .skip_tags(vec![
            "script", "style", "noscript", "template", "svg", "iframe", "nav", "footer", "form",
            "button", "head",
        ])
        // A model cannot see a picture; its description is what carries meaning.
        .add_handler(vec!["img"], |_: &dyn Handlers, image: &Element| {
            let alt = image.node.attr("alt");
            let alt = alt.as_deref().map_or("", str::trim);
            Some(if alt.is_empty() {
                "".into()
            } else {
                format!("[image: {alt}]").into()
            })
        })
        // Some sites, GitHub among them, put code in `<pre>` alone. Without a
        // fence a `#` comment line would read as a heading.
        .add_handler(vec!["pre"], |handlers: &dyn Handlers, pre: &Element| {
            let result = handlers.fallback(pre)?;
            let text = result.content.trim_matches('\n');
            if text.is_empty() || text.starts_with("```") {
                return Some(result);
            }
            let fence = if text.contains("```") { "````" } else { "```" };
            Some(format!("\n\n{fence}\n{text}\n{fence}\n\n").into())
        })
        // A link without words, such as an icon, would be a bare address.
        .add_handler(vec!["a"], |handlers: &dyn Handlers, link: &Element| {
            let words = handlers.walk_children_content(link.node, link.context);
            if words.trim().is_empty() {
                Some("".into())
            } else {
                handlers.fallback(link)
            }
        })
        .build();
    let text = converter.convert(html).unwrap_or_default();
    BLANK.replace_all(&text, "\n\n").trim().to_string()
}

/// Relative links are useless once the page is out of the browser.
fn absolute_links(text: &str, base: &Url) -> String {
    static LINK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"\]\(([^()\s]+)((?:\s+"[^"]*")?)\)"#).unwrap());
    LINK.replace_all(text, |found: &regex::Captures| {
        let (link, rest) = (&found[1], &found[2]);
        let link = if link.starts_with("data:") {
            "data:…".to_string()
        } else if link.starts_with('#') {
            link.to_string()
        } else {
            base.join(link)
                .map_or_else(|_| link.to_string(), String::from)
        };
        format!("]({link}{rest})")
    })
    .into_owned()
}

/// The few entities that show up in titles and snippets.
pub fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_content_and_drops_the_rest() {
        let filler = "Real words about the library. ".repeat(30);
        let page = format!(
            "<html><head><title>Tokio &amp; friends</title><style>.a{{}}</style></head><body>\
             <nav><a href=\"/\">Home</a></nav><main><h1>Guide</h1><p>{filler}</p>\
             <pre><code>cargo add tokio</code></pre><a href=\"../api/spawn\">spawn</a>\
             <script>alert(1)</script></main><footer>legal</footer></body></html>"
        );
        let base = Url::parse("https://docs.example/book/intro").unwrap();
        let out = html(&page, &base);
        assert_eq!(out.title.as_deref(), Some("Tokio & friends"));
        assert!(out.text.starts_with("# Guide"), "{}", out.text);
        assert!(out.text.contains("cargo add tokio"));
        assert!(out.text.contains("[spawn](https://docs.example/api/spawn)"));
        for dropped in ["alert", "Home", "legal", ".a{"] {
            assert!(!out.text.contains(dropped), "{dropped}: {}", out.text);
        }
    }

    #[test]
    fn clutter_goes_and_code_stays_as_written() {
        let base = Url::parse("https://a.example/").unwrap();
        let page = "<body><a href=\"/icon\"><svg></svg></a><a href=\"/badge\"><img src=\"b.png\"></a>\
                    <img src=\"spacer.gif\"><img src=\"d.png\" alt=\" Data flow \">\
                    <a href=\"/guide\">Guide</a><pre><code>auto f = [](int a) { return a; };</code></pre>\
                    <div><pre># build it\ncargo build <span>--release</span></pre></div></body>";
        let out = html(page, &base).text;
        assert!(out.contains("[image: Data flow]"), "{out}");
        assert!(out.contains("[Guide](https://a.example/guide)"), "{out}");
        assert!(out.contains("[](int a) { return a; }"), "{out}");
        assert!(
            out.contains("```\n# build it\ncargo build --release\n```"),
            "{out}"
        );
        assert_eq!(out.matches("```").count(), 4, "{out}");
        for dropped in ["/icon", "/badge", "spacer", ".png"] {
            assert!(!out.contains(dropped), "{dropped}: {out}");
        }
    }

    #[test]
    fn a_hollow_main_falls_back_to_the_whole_page() {
        let base = Url::parse("https://a.example/").unwrap();
        let out = html("<body><main></main><p>Outside text</p></body>", &base);
        assert!(out.text.contains("Outside text"));
        // `<mainnav>` is not `<main>`.
        let out = html("<body><mainnav>x</mainnav><p>Kept</p></body>", &base);
        assert!(out.text.contains("Kept"));
    }
}
