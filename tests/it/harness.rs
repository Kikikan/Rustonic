//! The server as a child process, and a minimal browser.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use reqwest::header::{CONTENT_TYPE, COOKIE, LOCATION, ORIGIN, SET_COOKIE};
use reqwest::{Method, StatusCode};
use rusqlite::Connection;
use tempfile::TempDir;

pub const PUBLIC_URL: &str = "http://localhost:4533";
pub const CLIENT_SECRET: &str = "s3cret & more";

/// A command for the server that uses the example configuration, with paths in `dir`. The music
/// folder is `dir/music`. What `dir/folders.toml` holds is added to the configuration.
pub fn command(dir: &TempDir) -> Command {
    let secret = dir.path().join("secret");
    fs::write(&secret, CLIENT_SECRET).unwrap();
    // Music folders can only be set in the file.
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("config.example.toml");
    let music = dir.path().join("music");
    fs::create_dir_all(&music).unwrap();
    let mut config = fs::read_to_string(example).unwrap().replace(
        r#"path = "/music""#,
        &format!("path = '{}'", music.display()),
    );
    if let Ok(more) = fs::read_to_string(dir.path().join("folders.toml")) {
        config.push_str(&more);
    }
    let config_path = dir.path().join("config.toml");
    fs::write(&config_path, config).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_Rustonic"));
    command
        .arg("--config")
        .arg(config_path)
        .env("RUSTONIC_PUBLIC_URL", PUBLIC_URL)
        .env("RUSTONIC_LISTEN", "127.0.0.1:0")
        .env("RUSTONIC_DATA_DIR", dir.path().join("data"))
        .env("RUSTONIC_CACHE_DIR", dir.path().join("cache"))
        .env("RUSTONIC_OIDC__CLIENT_SECRET_FILE", secret)
        .env_remove("RUST_LOG");
    command
}

pub struct Server {
    process: Child,
    pub address: String,
    log: Arc<Mutex<String>>,
    /// Keeps the data when only the server stops.
    dir: Arc<TempDir>,
}

impl Server {
    pub fn start(dir: &Arc<TempDir>) -> Self {
        Self::start_with(dir, &[])
    }

    pub fn start_with(dir: &Arc<TempDir>, env: &[(&str, &str)]) -> Self {
        let mut process = command(dir)
            .envs(env.iter().copied())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(process.stdout.take().unwrap()).lines();
        let mut early = String::new();
        let address = loop {
            let line = lines.next().expect("the server stopped early").unwrap();
            early.push_str(&line);
            early.push('\n');
            if let Some((_, address)) = line.split_once("listening on ") {
                break address.to_owned();
            }
        };
        let log = Arc::new(Mutex::new(early));
        // Keep reading, so the server never blocks on a full pipe.
        let target = Arc::clone(&log);
        std::thread::spawn(move || {
            for line in lines.map_while(Result::ok) {
                target.lock().unwrap().push_str(&(line + "\n"));
            }
        });
        Self {
            process,
            address,
            log,
            dir: Arc::clone(dir),
        }
    }

    pub fn log(&self) -> String {
        self.log.lock().unwrap().clone()
    }

    pub fn pid(&self) -> u32 {
        self.process.id()
    }

    /// Waits for a text, because the log arrives a moment after the response.
    pub fn assert_logged(&self, text: &str) {
        for _ in 0..50 {
            if self.log().contains(text) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("`{text}` is missing from the log:\n{}", self.log());
    }

    pub fn dir(&self) -> Arc<TempDir> {
        Arc::clone(&self.dir)
    }

    pub fn music_dir(&self) -> std::path::PathBuf {
        self.dir.path().join("music")
    }

    /// Where the database and its write-ahead log are.
    pub fn database_dir(&self) -> std::path::PathBuf {
        self.dir.path().join("data")
    }

    /// The server's own database, to check it or to move time forward.
    pub fn database(&self) -> Connection {
        Connection::open(self.dir.path().join("data/rustonic.db")).unwrap()
    }

    pub fn count(&self, table: &str) -> i64 {
        self.database()
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

pub struct Page {
    pub status: StatusCode,
    pub location: Option<String>,
    pub set_cookies: Vec<String>,
    pub headers: reqwest::header::HeaderMap,
    pub body: String,
}

/// Keeps cookies, does not follow redirects and sends the origin with every POST.
#[derive(Clone)]
pub struct Browser {
    address: String,
    http: reqwest::Client,
    pub cookies: BTreeMap<String, String>,
}

impl Browser {
    pub fn new(server: &Server) -> Self {
        Self {
            address: server.address.clone(),
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            cookies: BTreeMap::new(),
        }
    }

    pub async fn get(&mut self, path: &str) -> Page {
        self.send(Method::GET, path, None).await
    }

    pub async fn post(&mut self, path: &str) -> Page {
        self.send(Method::POST, path, Some(PUBLIC_URL)).await
    }

    pub async fn send(&mut self, method: Method, path: &str, origin: Option<&str>) -> Page {
        self.send_form(method, path, origin, None).await
    }

    /// Posts a form from our own pages.
    pub async fn submit(&mut self, path: &str, form: &str) -> Page {
        self.send_form(Method::POST, path, Some(PUBLIC_URL), Some(form))
            .await
    }

    pub async fn send_form(
        &mut self,
        method: Method,
        path: &str,
        origin: Option<&str>,
        form: Option<&str>,
    ) -> Page {
        let cookies: Vec<_> = self
            .cookies
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        let mut request = self
            .http
            .request(method, format!("http://{}{path}", self.address))
            .header(COOKIE, cookies.join("; "));
        if let Some(origin) = origin {
            request = request.header(ORIGIN, origin);
        }
        if let Some(form) = form {
            request = request
                .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(form.to_owned());
        }
        let response = request.send().await.unwrap();

        let headers = response.headers().clone();
        let set_cookies: Vec<_> = headers
            .get_all(SET_COOKIE)
            .iter()
            .map(|value| value.to_str().unwrap().to_owned())
            .collect();
        for cookie in &set_cookies {
            let (name, value) = cookie.split(';').next().unwrap().split_once('=').unwrap();
            if cookie.contains("Max-Age=0;") {
                self.cookies.remove(name);
            } else {
                self.cookies.insert(name.to_owned(), value.to_owned());
            }
        }
        Page {
            status: response.status(),
            location: headers
                .get(LOCATION)
                .map(|value| value.to_str().unwrap().to_owned()),
            set_cookies,
            headers,
            body: response.text().await.unwrap(),
        }
    }

    /// The account page, or `None` if it sends us to the sign-in page instead.
    pub async fn account(&mut self) -> Option<String> {
        let page = self.get("/account").await;
        if page.status == StatusCode::SEE_OTHER {
            assert_eq!(page.location.as_deref(), Some("/"));
            return None;
        }
        assert_eq!(page.status, StatusCode::OK);
        Some(page.body)
    }
}
