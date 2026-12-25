//! The restricted HTTPS client of the updater.
//!
//! `ureq` with `rustls` (ring) and the embedded Mozilla roots: pure Rust,
//! the same TLS stack on every machine, no dependency on the PC's
//! certificate store, and testable against a local server. TLS here is
//! defense in depth and privacy; what makes an update trustworthy is the
//! signed manifest and the pinned hash, not the connection.
//!
//! Redirects are followed by hand so every hop can be checked: GitHub
//! answers a release asset with a redirect to its asset hosts, and nothing
//! else may be contacted. Bodies are read through hard size limits, and
//! every request has a deadline.

use std::fmt;
use std::io::{Read, Write};
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::manifest::MAX_MANIFEST_BYTES;
use crate::url::{allowed_host, origin};
use crate::{Error, SignedManifest, VerifiedManifest};

/// Redirect hops followed before giving up (GitHub needs two).
const MAX_REDIRECTS: usize = 5;
/// Time allowed to open a connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Time allowed to fetch the manifest.
const MANIFEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Time allowed to download the installer (64 MiB at a slow 1 Mbit/s).
const DOWNLOAD_TIMEOUT: Duration = Duration::from_mins(15);

/// Which addresses the client may contact.
pub struct Rules {
    https_only: bool,
    permits: Box<dyn Fn(&str) -> bool + Send + Sync>,
}

impl Rules {
    /// Production rules: HTTPS to GitHub and its asset hosts only.
    #[must_use]
    pub fn github() -> Self {
        Self {
            https_only: true,
            permits: Box::new(|url| {
                origin(url).is_some_and(|(scheme, host)| scheme == "https" && allowed_host(&host))
            }),
        }
    }

    /// HTTPS to Wikipedia and its pictures only: covers the open collection
    /// does not have. Never for updates.
    #[must_use]
    pub fn wikipedia() -> Self {
        Self {
            https_only: true,
            permits: Box::new(|url| {
                origin(url).is_some_and(|(scheme, host)| {
                    scheme == "https" && matches!(host.as_str(), "en.wikipedia.org" | "upload.wikimedia.org")
                })
            }),
        }
    }

    /// Plain HTTP to addresses chosen by `permits`; for tests with a local
    /// server only.
    #[cfg(test)]
    fn local(permits: impl Fn(&str) -> bool + Send + Sync + 'static) -> Self {
        Self {
            https_only: false,
            permits: Box::new(permits),
        }
    }

    fn check(&self, url: &str) -> Result<(), Error> {
        if (self.permits)(url) {
            Ok(())
        } else {
            Err(Error::Host(url.chars().take(80).collect()))
        }
    }
}

impl fmt::Debug for Rules {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Rules")
            .field("https_only", &self.https_only)
            .finish_non_exhaustive()
    }
}

/// Fetches the manifest and the installer.
#[derive(Debug)]
pub struct Client {
    agent: ureq::Agent,
    rules: Rules,
}

impl Default for Client {
    fn default() -> Self {
        Self::new(Rules::github())
    }
}

impl Client {
    /// A client that obeys `rules`.
    #[must_use]
    pub fn new(rules: Rules) -> Self {
        let config = ureq::Agent::config_builder()
            .https_only(rules.https_only)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .http_status_as_error(false)
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .user_agent("overlan-updater")
            .build();
        Self {
            agent: config.into(),
            rules,
        }
    }

    /// Downloads and parses the manifest at `url`. The signature is not
    /// checked here; call [`SignedManifest::verify`].
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] when nothing is published yet; other errors for
    /// refused hosts, bad statuses, oversized or malformed bodies and
    /// network failures.
    pub fn fetch_manifest(&self, url: &str) -> Result<SignedManifest, Error> {
        let body = self.open(url, MANIFEST_TIMEOUT)?;
        let limit = MAX_MANIFEST_BYTES as u64;
        let mut bytes = Vec::new();
        body.into_reader()
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| Error::Transfer(e.to_string()))?;
        SignedManifest::from_json(&bytes)
    }

    /// Downloads a small public file of at most `max` bytes (cover art for
    /// the game library), under the same host rules and redirect checks.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] for a missing file, [`Error::Size`] when the file
    /// is larger than `max`, and the usual transfer errors.
    pub fn fetch_small(&self, url: &str, max: u64) -> Result<Vec<u8>, Error> {
        let body = self.open(url, MANIFEST_TIMEOUT)?;
        let mut bytes = Vec::new();
        body.into_reader()
            .take(max.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|e| Error::Transfer(e.to_string()))?;
        if bytes.len() as u64 > max {
            return Err(Error::Size(bytes.len() as u64));
        }
        Ok(bytes)
    }

    /// Streams the installer of `manifest` into `out`, refusing more bytes
    /// than the signed size, and checks the size and SHA-256 at the end.
    /// The caller must discard what was written when this fails.
    ///
    /// # Errors
    ///
    /// The transfer failed, writing failed, or the bytes are not the signed
    /// installer ([`Error::Mismatch`]).
    pub fn download(&self, manifest: &VerifiedManifest, out: &mut impl Write) -> Result<(), Error> {
        self.download_pinned(manifest.url(), manifest.size(), manifest.sha256(), out)
    }

    /// Streams the file at `url` into `out`, refusing more than `size`
    /// bytes, and checks the size and SHA-256 at the end. For files whose
    /// pins ship inside the app itself (such as Overlan Play's emulator
    /// cores). The caller must discard what was written when this fails.
    ///
    /// # Errors
    ///
    /// The transfer failed, writing failed, or the bytes do not match the
    /// pins ([`Error::Mismatch`]).
    pub fn download_pinned(
        &self,
        url: &str,
        size: u64,
        sha256: &[u8],
        out: &mut impl Write,
    ) -> Result<(), Error> {
        let body = self.open(url, DOWNLOAD_TIMEOUT)?;
        let mut reader = body.into_reader().take(size.saturating_add(1));
        let mut hasher = Sha256::new();
        let mut total = 0u64;
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let read = reader
                .read(&mut buffer)
                .map_err(|e| Error::Transfer(e.to_string()))?;
            if read == 0 {
                break;
            }
            total += read as u64;
            if total > size {
                return Err(Error::Mismatch);
            }
            hasher.update(&buffer[..read]);
            out.write_all(&buffer[..read])?;
        }
        out.flush()?;
        if total == size && hasher.finalize().as_slice() == sha256 {
            Ok(())
        } else {
            Err(Error::Mismatch)
        }
    }

    /// GET with manual, checked redirects. Only a 200 returns a body.
    fn open(&self, url: &str, timeout: Duration) -> Result<ureq::Body, Error> {
        let mut url = url.to_owned();
        for _ in 0..=MAX_REDIRECTS {
            self.rules.check(&url)?;
            let response = self
                .agent
                .get(&url)
                .config()
                .timeout_global(Some(timeout))
                .build()
                .call()
                .map_err(|e| Error::Transfer(e.to_string()))?;
            let status = response.status().as_u16();
            match status {
                200 => return Ok(response.into_body()),
                301 | 302 | 303 | 307 | 308 => {
                    let location = response
                        .headers()
                        .get("location")
                        .and_then(|v| v.to_str().ok())
                        .ok_or(Error::Status(status))?;
                    url = resolve(&url, location)?;
                }
                404 => return Err(Error::NotFound),
                other => return Err(Error::Status(other)),
            }
        }
        Err(Error::Redirects)
    }
}

/// The absolute URL a `Location` header points to, relative to `base`.
/// Only absolute URLs and absolute paths are understood; anything else is
/// refused rather than guessed.
fn resolve(base: &str, location: &str) -> Result<String, Error> {
    if location.starts_with("https://") || location.starts_with("http://") {
        return Ok(location.to_owned());
    }
    if location.starts_with('/') && !location.starts_with("//") && !location.contains('\\') {
        let scheme_end = base.find("://").ok_or_else(|| Error::Host(base.to_owned()))? + 3;
        let host_end = base[scheme_end..]
            .find(['/', '?', '#'])
            .map_or(base.len(), |i| scheme_end + i);
        return Ok(format!("{}{location}", &base[..host_end]));
    }
    Err(Error::Host(location.chars().take(80).collect()))
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::io::{BufRead, BufReader};
    use std::net::{SocketAddr, TcpListener};
    use std::sync::Arc;
    use std::thread;

    use super::*;
    use crate::{INSTALLER_NAME, Version, encode_hex, installer_url};

    /// A canned HTTP server: path to (status, extra headers, body).
    type Routes = Vec<(&'static str, u16, Vec<(&'static str, String)>, Vec<u8>)>;

    fn serve(routes: Routes) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| panic!("{e}"));
        let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        let routes = Arc::new(routes);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let routes = Arc::clone(&routes);
                thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap_or_else(|e| panic!("{e}")));
                    let mut request_line = String::new();
                    let _ = reader.read_line(&mut request_line);
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) <= 2 {
                            break;
                        }
                    }
                    let path = request_line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                    let (status, headers, body) = routes
                        .iter()
                        .find(|(p, ..)| *p == path)
                        .map_or((404, Vec::new(), Vec::new()), |(_, s, h, b)| {
                            (*s, h.clone(), b.clone())
                        });
                    let mut head = format!(
                        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n",
                        body.len()
                    );
                    for (name, value) in headers {
                        let _ = write!(head, "{name}: {value}\r\n");
                    }
                    head.push_str("\r\n");
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&body);
                });
            }
        });
        addr
    }

    fn client(addr: SocketAddr) -> Client {
        let prefix = format!("http://{addr}/");
        Client::new(Rules::local(move |url| url.starts_with(&prefix)))
    }

    fn verified(body: &[u8], url: String) -> VerifiedManifest {
        let version = Version::new(0, 2, 0);
        let mut manifest = SignedManifest {
            version: version.to_string(),
            url: installer_url(version, INSTALLER_NAME),
            sha256: encode_hex(&Sha256::digest(body)),
            size: body.len() as u64,
            notes: String::new(),
            signature: String::new(),
        };
        let key = ed25519_dalek::SigningKey::from_bytes(&[3; 32]);
        manifest.sign(&key);
        let verified = manifest
            .verify(&key.verifying_key().to_bytes())
            .unwrap_or_else(|e| panic!("{e}"));
        // The production URL rules refuse a local address, so the tests
        // aim the verified manifest at their server afterwards.
        verified.for_test(url)
    }

    #[test]
    fn fetches_a_manifest_through_a_redirect() {
        let json = br#"{"version":"0.2.0","url":"u","sha256":"h","size":1,"signature":"s"}"#.to_vec();
        let addr = serve(vec![
            (
                "/latest.json",
                302,
                vec![("Location", "/real.json".to_owned())],
                Vec::new(),
            ),
            ("/real.json", 200, Vec::new(), json),
        ]);
        let manifest = client(addr)
            .fetch_manifest(&format!("http://{addr}/latest.json"))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(manifest.version, "0.2.0");
    }

    #[test]
    fn a_missing_release_is_not_found_rather_than_a_failure() {
        let addr = serve(Vec::new());
        let result = client(addr).fetch_manifest(&format!("http://{addr}/latest.json"));
        assert!(matches!(result, Err(Error::NotFound)), "{result:?}");
    }

    #[test]
    fn other_statuses_and_foreign_redirects_are_refused() {
        let addr = serve(vec![
            ("/err", 500, Vec::new(), Vec::new()),
            (
                "/away",
                302,
                vec![("Location", "https://evil.example/x".to_owned())],
                Vec::new(),
            ),
            ("/loop", 302, vec![("Location", "/loop".to_owned())], Vec::new()),
            ("/nolocation", 302, Vec::new(), Vec::new()),
        ]);
        let client = client(addr);
        let get = |path: &str| client.fetch_manifest(&format!("http://{addr}{path}"));
        assert!(matches!(get("/err"), Err(Error::Status(500))));
        assert!(matches!(get("/away"), Err(Error::Host(_))));
        assert!(matches!(get("/loop"), Err(Error::Redirects)));
        assert!(matches!(get("/nolocation"), Err(Error::Status(302))));
    }

    #[test]
    fn production_rules_only_reach_github() {
        let client = Client::default();
        for url in [
            "http://github.com/x",
            "https://example.com/x",
            "https://github.com.evil.example/x",
            "https://127.0.0.1/x",
            "https://github.com:8443/x",
        ] {
            assert!(
                matches!(client.fetch_manifest(url), Err(Error::Host(_))),
                "{url} was not refused before connecting"
            );
        }
    }

    #[test]
    fn an_oversized_manifest_is_refused() {
        let addr = serve(vec![(
            "/big",
            200,
            Vec::new(),
            vec![b' '; MAX_MANIFEST_BYTES + 10],
        )]);
        let result = client(addr).fetch_manifest(&format!("http://{addr}/big"));
        assert!(matches!(result, Err(Error::ManifestTooLarge(_))), "{result:?}");
    }

    #[test]
    fn downloads_the_signed_installer() {
        let body: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let addr = serve(vec![("/setup.exe", 200, Vec::new(), body.clone())]);
        let manifest = verified(&body, format!("http://{addr}/setup.exe"));
        let mut out = Vec::new();
        client(addr)
            .download(&manifest, &mut out)
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(out, body);
    }

    #[test]
    fn refuses_a_different_installer_of_the_same_size() {
        let body = vec![1u8; 4096];
        let mut served = body.clone();
        served[100] ^= 1;
        let addr = serve(vec![("/setup.exe", 200, Vec::new(), served)]);
        let manifest = verified(&body, format!("http://{addr}/setup.exe"));
        let result = client(addr).download(&manifest, &mut Vec::new());
        assert!(matches!(result, Err(Error::Mismatch)), "{result:?}");
    }

    #[test]
    fn refuses_a_longer_or_shorter_installer_than_signed() {
        let body = vec![1u8; 4096];
        for served in [vec![1u8; 4097], vec![1u8; 4095], vec![1u8; 1_000_000]] {
            let addr = serve(vec![("/setup.exe", 200, Vec::new(), served)]);
            let manifest = verified(&body, format!("http://{addr}/setup.exe"));
            let mut out = Vec::new();
            let result = client(addr).download(&manifest, &mut out);
            assert!(matches!(result, Err(Error::Mismatch)), "{result:?}");
            assert!(
                out.len() <= 4096,
                "wrote {} bytes past the signed size",
                out.len()
            );
        }
    }

    /// Talks to the real GitHub: `cargo test -p overlan-update -- --ignored`.
    #[test]
    #[ignore = "needs the internet"]
    fn the_real_manifest_address_answers_even_before_any_release() {
        match Client::default().fetch_manifest(crate::MANIFEST_URL) {
            Err(Error::NotFound) => {}
            Ok(manifest) => assert!(manifest.verify(&crate::PUBLIC_KEY).is_ok(), "{manifest:?}"),
            Err(e) => panic!("{e}"),
        }
    }

    /// A release asset of another public repository takes the same road as
    /// ours will: github.com, then a redirect to the asset host.
    #[test]
    #[ignore = "needs the internet"]
    fn a_real_release_asset_is_reached_through_githubs_redirect() {
        let url = "https://github.com/cli/cli/releases/download/v2.40.0/gh_2.40.0_checksums.txt";
        let body = Client::default()
            .open(url, MANIFEST_TIMEOUT)
            .unwrap_or_else(|e| panic!("{e}"));
        let mut text = String::new();
        body.into_reader()
            .take(1 << 20)
            .read_to_string(&mut text)
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(text.contains("gh_2.40.0_windows_amd64.zip"), "{text:.200}");
    }

    #[test]
    fn relative_locations_resolve_against_the_current_origin() {
        assert_eq!(
            resolve("https://github.com/a/b?x=1", "/c/d").unwrap_or_default(),
            "https://github.com/c/d"
        );
        assert_eq!(
            resolve("https://github.com", "/c").unwrap_or_default(),
            "https://github.com/c"
        );
        assert_eq!(
            resolve(
                "https://github.com/a",
                "https://objects.githubusercontent.com/z?q=1"
            )
            .unwrap_or_default(),
            "https://objects.githubusercontent.com/z?q=1"
        );
        for bad in [
            "//evil.example/x",
            "x/y",
            "../x",
            "/\\evil.example",
            "ftp://x/y",
            "",
        ] {
            assert!(resolve("https://github.com/a", bad).is_err(), "{bad:?}");
        }
    }
}
