//! Asks MusicBrainz, Wikidata, Wikipedia, Wikimedia Commons and the Cover Art Archive.
//!
//! MusicBrainz knows the Wikidata item of an artist or album. The item names the article in the
//! English Wikipedia and, for artists, a picture on Wikimedia Commons. Sometimes MusicBrainz
//! links to the article itself.

use std::fmt;
use std::time::Duration;

use reqwest::redirect::Policy;
use reqwest::{Client, StatusCode, Url};
use serde_json::Value;
use tokio::sync::{Mutex, Semaphore};
use tokio::time::{Instant, sleep_until};

use crate::db::online::Text;
use crate::library::tags::image_type;

/// The program and its project page, as MusicBrainz, ListenBrainz and Wikimedia ask for. Nothing about users.
pub const USER_AGENT: &str = concat!(
    "Rustonic/",
    env!("CARGO_PKG_VERSION"),
    " (",
    env!("CARGO_PKG_REPOSITORY"),
    ")"
);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// MusicBrainz allows one request per second. Counted from the end of the one before.
const MUSICBRAINZ_PAUSE: Duration = Duration::from_secs(1);
/// It often answers that it is busy, and works a second later.
const MUSICBRAINZ_ATTEMPTS: usize = 3;
const MAX_REDIRECTS: usize = 5;
const MAX_ANSWER: usize = 4 * 1024 * 1024;
const MAX_PICTURE: usize = 10 * 1024 * 1024;
const PARALLEL_DOWNLOADS: usize = 2;
/// Pictures are asked for in this width, which is the largest that apps get.
const PICTURE_WIDTH: u32 = crate::library::covers::MAX_SIZE;

/// The only domains that are contacted, also after a redirect. The Cover Art Archive keeps its
/// images at archive.org.
const DOMAINS: &[&str] = &[
    "musicbrainz.org",
    "wikidata.org",
    "wikipedia.org",
    "wikimedia.org",
    "coverartarchive.org",
    "archive.org",
];

/// A service that could not answer. Asking again later may help.
#[derive(Debug)]
pub enum Problem {
    Busy(String),
    Other(String),
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy(text) | Self::Other(text) => f.write_str(text),
        }
    }
}

impl From<reqwest::Error> for Problem {
    fn from(error: reqwest::Error) -> Self {
        // The cause, such as a failed connection, is not part of reqwest's own message.
        let cause = std::error::Error::source(&error).map(|cause| format!(": {cause}"));
        Self::Other(format!("{error}{}", cause.unwrap_or_default()))
    }
}

/// `None` means that the service has nothing.
type Answer<T> = Result<Option<T>, Problem>;

pub struct Download {
    pub url: String,
    pub data: Vec<u8>,
    pub page: Option<String>,
    pub licence: Option<String>,
}

/// Text and picture come from different services, so one can fail without the other.
pub struct Found {
    pub text: Answer<Text>,
    pub picture: Answer<Download>,
}

pub struct Services {
    http: Client,
    /// Replaces all services in tests.
    test_url: Option<Url>,
    /// When MusicBrainz may be asked again. Locked during a request.
    musicbrainz: Mutex<Option<Instant>>,
    downloads: Semaphore,
}

#[derive(Clone, Copy)]
enum Service {
    MusicBrainz,
    Wikidata,
    Wikipedia,
    Commons,
    CoverArt,
}

impl Service {
    fn host(self) -> &'static str {
        match self {
            Self::MusicBrainz => "musicbrainz.org",
            Self::Wikidata => "www.wikidata.org",
            Self::Wikipedia => "en.wikipedia.org",
            Self::Commons => "commons.wikimedia.org",
            Self::CoverArt => "coverartarchive.org",
        }
    }
}

impl Services {
    pub fn new(test_url: Option<&str>) -> Result<Self, Box<dyn std::error::Error>> {
        let test_url = test_url.map(Url::parse).transpose()?;
        let test = test_url.clone();
        let http = Client::builder()
            .user_agent(USER_AGENT)
            .timeout(REQUEST_TIMEOUT)
            .referer(false)
            .redirect(Policy::custom(move |attempt| {
                if attempt.previous().len() > MAX_REDIRECTS {
                    attempt.error("too many redirects")
                } else if is_known(attempt.url(), test.as_ref()) {
                    attempt.follow()
                } else {
                    attempt.error("redirect to an unknown server")
                }
            }))
            .build()?;
        Ok(Self {
            http,
            test_url,
            musicbrainz: Mutex::default(),
            downloads: Semaphore::new(PARALLEL_DOWNLOADS),
        })
    }

    pub async fn artist(&self, id: &str) -> Found {
        let artist = match self.musicbrainz("artist", id, "url-rels").await {
            Ok(artist) => artist,
            Err(problem) => return unreachable_musicbrainz(&problem),
        };
        let artist = artist.unwrap_or_default();
        let item = wikidata_item(&artist);
        let (text, picture) = tokio::join!(
            self.text(article_title(&artist), item.as_deref()),
            self.portrait(item.as_deref())
        );
        Found { text, picture }
    }

    /// `id` is that of a release. The article is about its release group: all editions together.
    pub async fn album(&self, id: &str, wants_cover: bool) -> Found {
        let include = "release-groups+url-rels+release-group-level-rels";
        let release = match self.musicbrainz("release", id, include).await {
            Ok(release) => release,
            Err(problem) => return unreachable_musicbrainz(&problem),
        };
        let Some(release) = release else {
            return Found {
                text: Ok(None),
                picture: Ok(None),
            };
        };
        let group = &release["release-group"];
        let item = wikidata_item(group).or_else(|| wikidata_item(&release));
        let title = article_title(group).or_else(|| article_title(&release));
        let text = self.text(title, item.as_deref());
        let cover = async {
            if wants_cover {
                self.cover(id, group["id"].as_str()).await
            } else {
                Ok(None)
            }
        };
        let (text, picture) = tokio::join!(text, cover);
        Found { text, picture }
    }

    async fn musicbrainz(&self, entity: &str, id: &str, include: &str) -> Answer<Value> {
        let mut url = self.url(Service::MusicBrainz, &format!("/ws/2/{entity}/{id}"))?;
        // A plus sign separates the parts and must not be escaped.
        url.set_query(Some(&format!("inc={include}&fmt=json")));
        let mut attempt = 1;
        loop {
            let mut next = self.musicbrainz.lock().await;
            if let Some(next) = *next {
                sleep_until(next).await;
            }
            // Counts even if this request is given up.
            *next = Some(Instant::now() + MUSICBRAINZ_PAUSE);
            let answer = self.json(url.clone()).await;
            *next = Some(Instant::now() + MUSICBRAINZ_PAUSE);
            drop(next);
            match answer {
                Err(Problem::Busy(_)) if attempt < MUSICBRAINZ_ATTEMPTS => attempt += 1,
                answer => return answer,
            }
        }
    }

    /// The introduction of an article in the English Wikipedia: the one with this title,
    /// otherwise the one of the Wikidata item.
    async fn text(&self, title: Option<String>, item: Option<&str>) -> Answer<Text> {
        let title = match (title, item) {
            (Some(title), _) => Some(title),
            (None, Some(item)) => self.title_of(item).await?,
            (None, None) => None,
        };
        let Some(title) = title else {
            return Ok(None);
        };
        let query = [
            ("prop", "extracts|info"),
            ("inprop", "url"),
            ("exintro", "1"),
            ("explaintext", "1"),
            ("redirects", "1"),
            ("titles", title.as_str()),
        ];
        let Some(page) = self.wiki_page(Service::Wikipedia, &query).await? else {
            return Ok(None);
        };
        let text = page["extract"].as_str().unwrap_or_default().trim();
        let address = page["fullurl"].as_str();
        Ok(address.filter(|_| !text.is_empty()).map(|page| Text {
            text: text.to_owned(),
            page: page.to_owned(),
        }))
    }

    /// The title of the item's article.
    async fn title_of(&self, item: &str) -> Answer<String> {
        let path = format!("/w/rest.php/wikibase/v1/entities/items/{item}/sitelinks/enwiki");
        let link = self.json(self.url(Service::Wikidata, &path)?).await?;
        Ok(link.and_then(|link| link["title"].as_str().map(str::to_owned)))
    }

    /// The item's picture on Wikimedia Commons.
    async fn portrait(&self, item: Option<&str>) -> Answer<Download> {
        let Some(item) = item else {
            return Ok(None);
        };
        let path = format!("/w/rest.php/wikibase/v1/entities/items/{item}/statements");
        let mut url = self.url(Service::Wikidata, &path)?;
        url.set_query(Some("property=P18"));
        let Some(statements) = self.json(url).await? else {
            return Ok(None);
        };
        let Some(name) = best_picture(&statements) else {
            return Ok(None);
        };
        let title = format!("File:{name}");
        let width = PICTURE_WIDTH.to_string();
        let query = [
            ("prop", "imageinfo"),
            ("iiprop", "url|extmetadata"),
            ("iiextmetadatafilter", "LicenseShortName"),
            ("iiurlwidth", width.as_str()),
            ("titles", title.as_str()),
        ];
        let Some(page) = self.wiki_page(Service::Commons, &query).await? else {
            return Ok(None);
        };
        let info = &page["imageinfo"][0];
        // Without the page, nobody could find out who made the picture.
        let (Some(url), Some(source)) =
            (info["thumburl"].as_str(), info["descriptionurl"].as_str())
        else {
            return Ok(None);
        };
        let licence = info["extmetadata"]["LicenseShortName"]["value"].as_str();
        Ok(self.download(url).await?.map(|data| Download {
            url: url.to_owned(),
            data,
            page: Some(source.to_owned()),
            licence: licence.map(str::to_owned),
        }))
    }

    /// The front cover of this release, otherwise of another edition.
    async fn cover(&self, release: &str, group: Option<&str>) -> Answer<Download> {
        let group = group.map(|id| ("release-group", id));
        for (entity, id) in std::iter::once(("release", release)).chain(group) {
            let path = format!("/{entity}/{id}/front-{PICTURE_WIDTH}");
            let url = self.url(Service::CoverArt, &path)?;
            if let Some(data) = self.download(url.as_str()).await? {
                return Ok(Some(Download {
                    url: url.into(),
                    data,
                    page: None,
                    licence: None,
                }));
            }
        }
        Ok(None)
    }

    /// Loads a picture. Anything that is not a JPEG, PNG or WebP image counts as nothing.
    pub async fn download(&self, url: &str) -> Answer<Vec<u8>> {
        let url = Url::parse(url).map_err(|error| Problem::Other(format!("{url}: {error}")))?;
        let _permit = self.downloads.acquire().await;
        let data = self.get(url, MAX_PICTURE).await?;
        Ok(data.filter(|data| image_type(data).is_some()))
    }

    /// The only page of a query to Wikipedia or Wikimedia Commons.
    async fn wiki_page(&self, service: Service, query: &[(&str, &str)]) -> Answer<Value> {
        let mut url = self.url(service, "/w/api.php")?;
        url.query_pairs_mut()
            .extend_pairs([("action", "query"), ("format", "json")])
            .append_pair("formatversion", "2")
            .extend_pairs(query);
        let Some(mut answer) = self.json(url.clone()).await? else {
            return Ok(None);
        };
        // These services report errors with the status 200.
        if let Some(code) = answer["error"]["code"].as_str() {
            return Err(Problem::Other(format!("{url}: error {code}")));
        }
        let page = answer["query"]["pages"][0].take();
        Ok((page.is_object() && page["missing"] != true).then_some(page))
    }

    fn url(&self, service: Service, path: &str) -> Result<Url, Problem> {
        let host = service.host();
        let text = match &self.test_url {
            Some(test) => format!("{}{host}{path}", test.as_str()),
            None => format!("https://{host}{path}"),
        };
        Url::parse(&text).map_err(|error| Problem::Other(format!("{text}: {error}")))
    }

    async fn json(&self, url: Url) -> Answer<Value> {
        let Some(data) = self.get(url.clone(), MAX_ANSWER).await? else {
            return Ok(None);
        };
        serde_json::from_slice(&data)
            .map(Some)
            .map_err(|error| Problem::Other(format!("{url}: {error}")))
    }

    async fn get(&self, url: Url, limit: usize) -> Answer<Vec<u8>> {
        if !is_known(&url, self.test_url.as_ref()) {
            return Err(Problem::Other(format!("{url} is on an unknown server")));
        }
        let mut response = self.http.get(url.clone()).send().await?;
        let status = response.status();
        match status {
            StatusCode::NOT_FOUND | StatusCode::GONE => return Ok(None),
            StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE => {
                return Err(Problem::Busy(format!("{url} answered {status}")));
            }
            status if !status.is_success() => {
                return Err(Problem::Other(format!("{url} answered {status}")));
            }
            _ => {}
        }
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if data.len() + chunk.len() > limit {
                return Err(Problem::Other(format!("the answer of {url} is too large")));
            }
            data.extend_from_slice(&chunk);
        }
        Ok(Some(data))
    }
}

fn unreachable_musicbrainz(problem: &Problem) -> Found {
    let problem = || Problem::Other(problem.to_string());
    Found {
        text: Err(problem()),
        picture: Err(problem()),
    }
}

fn is_known(url: &Url, test: Option<&Url>) -> bool {
    if let Some(test) = test {
        return url.origin() == test.origin();
    }
    let known = |host: &str| {
        DOMAINS.iter().any(|domain| {
            host.strip_suffix(domain)
                .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
        })
    };
    url.scheme() == "https" && url.port().is_none() && url.host_str().is_some_and(known)
}

/// The addresses of one type that MusicBrainz links to.
fn links<'a>(entity: &'a Value, kind: &'a str) -> impl Iterator<Item = &'a str> {
    let relations = entity["relations"].as_array().into_iter().flatten();
    relations
        .filter(move |relation| relation["type"] == kind && relation["ended"] != true)
        .filter_map(|relation| relation["url"]["resource"].as_str())
}

/// The title of the linked article, if it is in the English Wikipedia.
fn article_title(entity: &Value) -> Option<String> {
    links(entity, "wikipedia").find_map(|link| {
        let url = Url::parse(link).ok()?;
        let title = url.path().strip_prefix("/wiki/")?;
        // Decoded as the value of a form field, in which these two characters would be special.
        let field = format!("={}", title.replace('+', "%2B").replace('&', "%26"));
        let (_, title) = form_urlencoded::parse(field.as_bytes()).next()?;
        let is_english = url.host_str() == Some("en.wikipedia.org");
        (is_english && !title.is_empty()).then(|| title.replace('_', " "))
    })
}

/// The Wikidata item, such as `Q45188`, that MusicBrainz links to.
fn wikidata_item(entity: &Value) -> Option<String> {
    links(entity, "wikidata")
        .filter_map(|link| link.rsplit('/').next())
        .find(|item| {
            item.strip_prefix('Q').is_some_and(|digits| {
                !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
            })
        })
        .map(str::to_owned)
}

/// The file name of the preferred picture, otherwise of the first one that is not outdated.
fn best_picture(statements: &Value) -> Option<&str> {
    let pictures = statements["P18"].as_array()?;
    let ranked = |rank: &str| pictures.iter().find(|picture| picture["rank"] == rank);
    ranked("preferred").or_else(|| ranked("normal"))?["value"]["content"].as_str()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn only_the_services_are_contacted() {
        let known = |url: &str| is_known(&Url::parse(url).unwrap(), None);
        for url in [
            "https://musicbrainz.org/ws/2",
            "https://upload.wikimedia.org/a.jpg",
            "https://dn711102.ca.archive.org/a.jpg",
        ] {
            assert!(known(url), "{url}");
        }
        for url in [
            "http://musicbrainz.org/ws/2",
            "https://musicbrainz.org:8443/",
            "https://notarchive.org/",
            "https://archive.org.example.com/",
            "https://192.168.1.1/",
        ] {
            assert!(!known(url), "{url}");
        }
        let test = Url::parse("http://localhost:1234").unwrap();
        let other = Url::parse("http://localhost:1235/x").unwrap();
        assert!(is_known(&test.join("/x").unwrap(), Some(&test)));
        assert!(!is_known(&other, Some(&test)));
    }

    #[test]
    fn wikidata_items_are_checked() {
        let entity = |url: &str, ended: bool| {
            json!({"relations": [
                {"type": "discogs", "url": {"resource": "https://www.discogs.com/Q1"}},
                {"type": "wikidata", "ended": ended, "url": {"resource": url}},
            ]})
        };
        let good = entity("https://www.wikidata.org/wiki/Q45188", false);
        assert_eq!(wikidata_item(&good).as_deref(), Some("Q45188"));
        for (url, ended) in [
            ("https://www.wikidata.org/wiki/Q45188", true),
            ("https://www.wikidata.org/wiki/Q", false),
            ("https://www.wikidata.org/wiki/Q1?x=../", false),
        ] {
            assert_eq!(wikidata_item(&entity(url, ended)), None, "{url}");
        }
        assert_eq!(wikidata_item(&json!({})), None);
    }

    #[test]
    fn titles_come_from_links_to_the_english_wikipedia() {
        let title = |links: &[&str]| {
            let relations: Vec<_> = links
                .iter()
                .map(|url| json!({"type": "wikipedia", "url": {"resource": url}}))
                .collect();
            article_title(&json!({ "relations": relations }))
        };
        for (path, expected) in [
            ("Otonoke", "Otonoke"),
            ("C%C3%B6_Shu_Nie", "Cö Shu Nie"),
            ("A+B_&_C=D", "A+B & C=D"),
        ] {
            let link = format!("https://en.wikipedia.org/wiki/{path}");
            let other = "https://ja.wikipedia.org/wiki/X";
            assert_eq!(title(&[other, link.as_str()]).as_deref(), Some(expected));
        }
        assert_eq!(title(&["https://ja.wikipedia.org/wiki/X"]), None);
        assert_eq!(title(&["https://en.wikipedia.org/wiki/"]), None);
        assert_eq!(title(&[]), None);
    }

    #[test]
    fn preferred_pictures_win_and_deprecated_ones_do_not_count() {
        let statements = |ranks: &[&str]| {
            let list: Vec<_> = ranks
                .iter()
                .map(|rank| json!({"rank": rank, "value": {"content": format!("{rank}.jpg")}}))
                .collect();
            json!({ "P18": list })
        };
        let best = |ranks: &[&str]| best_picture(&statements(ranks)).map(str::to_owned);
        assert_eq!(best(&["normal", "preferred"]).unwrap(), "preferred.jpg");
        assert_eq!(best(&["deprecated", "normal"]).unwrap(), "normal.jpg");
        assert_eq!(best(&["deprecated"]), None);
        assert_eq!(best_picture(&json!({})), None);
    }
}
