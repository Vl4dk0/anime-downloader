use anyhow::Result;
use once_cell::sync::Lazy;
use scraper::{Html, Selector};
use std::{collections::HashSet, fmt};
use url::Url;

static CONTENT: Lazy<Selector> = Lazy::new(|| {
    Selector::parse("div.directory-list a.directory-item[href]").expect("static content selector")
});
static NAME: Lazy<Selector> =
    Lazy::new(|| Selector::parse(".item-name").expect("static name selector"));
static PAGINATION: Lazy<Selector> =
    Lazy::new(|| Selector::parse("a.tab-btn[href]").expect("static pagination selector"));
static EPISODE_FILE: Lazy<Selector> = Lazy::new(|| {
    Selector::parse("div.directory-list a.directory-item[href$=\".mp4.php\" i]")
        .expect("static episode selector")
});
/// Selects on what the link does, because the site's styling classes change.
static DOWNLOAD: Lazy<Selector> = Lazy::new(|| {
    Selector::parse("a[download][href$=\".mp4\" i]").expect("static download selector")
});

#[derive(Debug)]
pub struct LayoutError {
    url: Url,
    expected: &'static str,
}
impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "no {} found on {}; the page may be empty or the site layout may have changed",
            self.expected, self.url
        )
    }
}
impl std::error::Error for LayoutError {}

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub url: Url,
}

fn links(
    html: &str,
    base: &Url,
    selector: &Selector,
    skip_active: bool,
    require_name: bool,
) -> Vec<Entry> {
    let doc = Html::parse_document(html);
    let mut seen = HashSet::new();
    doc.select(selector)
        .filter(|element| {
            !skip_active
                || !element
                    .value()
                    .attr("class")
                    .unwrap_or_default()
                    .split_whitespace()
                    .any(|class| class == "active")
        })
        .filter_map(|element| {
            let href = element.value().attr("href")?;
            let url = match base.join(href) {
                Ok(url) if matches!(url.scheme(), "http" | "https") => url,
                Ok(_) => {
                    tracing::warn!(%base, href, "skipping non-HTTP link");
                    return None;
                }
                Err(error) => {
                    tracing::warn!(%base, href, %error, "skipping invalid link");
                    return None;
                }
            };
            let name = element
                .select(&NAME)
                .next()
                .map(|name| name.text().collect::<String>())
                .unwrap_or_else(|| element.text().collect());
            let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
            if name.is_empty() && require_name {
                tracing::warn!(%base, href, "skipping link without a name");
                return None;
            }
            if !seen.insert(url.clone()) {
                return None;
            }
            Some(Entry { name, url })
        })
        .collect()
}

/// Unlike `entries`, an empty result is valid: the site serves some catalog
/// letters (e.g. "X") as a well-formed page with no series in it.
///
/// An empty series page suggests other series in the same markup, so only links
/// inside the page's own folder count.
pub fn listing(html: &str, base: &Url) -> Vec<Entry> {
    links(html, base, &CONTENT, false, true)
        .into_iter()
        .filter(|entry| {
            let inside = entry.url.path().strip_prefix(base.path());
            inside.is_some_and(|path| !path.is_empty())
        })
        .collect()
}

pub fn entries(html: &str, base: &Url) -> Result<Vec<Entry>> {
    let entries = listing(html, base);
    if entries.is_empty() {
        return Err(LayoutError {
            url: base.clone(),
            expected: "entries",
        }
        .into());
    }
    Ok(entries)
}

/// Series and seasons are folders directly under the page that lists them, but
/// the site links some of them to a broken page inside the folder.
pub fn child_folder(listing: &Url, url: Url) -> Url {
    listing
        .make_relative(&url)
        .as_deref()
        .and_then(|path| path.split_once('/'))
        .filter(|(folder, inside)| *folder != ".." && !inside.is_empty())
        .and_then(|(folder, _)| listing.join(&format!("{folder}/")).ok())
        .unwrap_or(url)
}

/// The site mixes `.mp4.php` and `.MP4.php`.
pub fn is_video_page(url: &Url) -> bool {
    url.path().to_ascii_lowercase().ends_with(".mp4.php")
}

pub fn pagination(html: &str, base: &Url) -> Vec<Url> {
    links(html, base, &PAGINATION, true, false)
        .into_iter()
        .map(|entry| entry.url)
        .filter(|url| url != base)
        .collect()
}

pub fn episode_file(html: &str, base: &Url) -> Result<Url> {
    first_link(html, base, &EPISODE_FILE, "episode file")
}

pub fn download_link(html: &str, base: &Url) -> Result<Url> {
    first_link(html, base, &DOWNLOAD, "download button")
}

fn first_link(html: &str, base: &Url, selector: &Selector, label: &'static str) -> Result<Url> {
    links(html, base, selector, false, false)
        .into_iter()
        .next()
        .map(|entry| entry.url)
        .ok_or_else(|| {
            LayoutError {
                url: base.clone(),
                expected: label,
            }
            .into()
        })
}
