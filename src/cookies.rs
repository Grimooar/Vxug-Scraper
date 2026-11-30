use anyhow::{Context, Result, anyhow};
use cookie::time::OffsetDateTime;
use cookie::{Cookie, SameSite};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;
use url::Url;
use wreq::cookie::Jar;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CookieData {
    pub name: String,
    pub value: String,
    #[serde(default)]
    pub domain: String,
    #[serde(default = "root_path")]
    pub path: String,
    #[serde(default)]
    pub secure: bool,
    #[serde(default, rename = "httpOnly", alias = "http_only")]
    pub http_only: bool,
    #[serde(
        default,
        rename = "expires",
        alias = "expirationDate",
        alias = "expiry",
        alias = "expiration"
    )]
    pub expires: Option<f64>,
    #[serde(default, rename = "sameSite", alias = "same_site")]
    pub same_site: Option<String>,
}

fn root_path() -> String {
    "/".to_string()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CookieFile {
    #[serde(default)]
    pub cookies: Vec<CookieData>,
    #[serde(default, rename = "userAgent", alias = "user_agent")]
    pub user_agent: Option<String>,
}

impl CookieData {
    pub fn is_expired(&self, now_unix: f64) -> bool {
        self.expires.is_some_and(|exp| exp > 0.0 && exp <= now_unix)
    }

    pub fn scope_url(&self, fallback: &str) -> String {
        let fallback_host = Url::parse(fallback)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_else(|| "vx-underground.org".into());
        let host = if self.domain.trim().is_empty() {
            fallback_host
        } else {
            self.domain.trim_start_matches('.').to_string()
        };
        format!("https://{host}/")
    }
}

pub fn prune_expired(cookies: Vec<CookieData>) -> Vec<CookieData> {
    let now = OffsetDateTime::now_utc().unix_timestamp() as f64;
    cookies
        .into_iter()
        .filter(|cookie| !cookie.is_expired(now))
        .collect()
}

pub fn parse_cookie_header(header: &str, domain: &str) -> Vec<CookieData> {
    let header = header.trim();
    let header = if header
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("cookie:"))
    {
        header[7..].trim()
    } else {
        header
    };
    header
        .split(';')
        .filter_map(|part| {
            let (name, value) = part.split_once('=')?;
            let name = name.trim();
            if name.is_empty() {
                return None;
            }
            Some(CookieData {
                name: name.to_string(),
                value: value.trim().to_string(),
                domain: domain.to_string(),
                path: "/".into(),
                secure: true,
                http_only: false,
                expires: None,
                same_site: None,
            })
        })
        .collect()
}

pub fn parse_netscape(text: &str) -> Vec<CookieData> {
    let mut out = Vec::new();
    for raw in text.lines() {
        let mut line = raw.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        let mut http_only = false;
        if line.starts_with("#HttpOnly_") {
            http_only = true;
            line = line.trim_start_matches("#HttpOnly_");
        } else if line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        let fields = if fields.len() >= 7 {
            fields
        } else {
            line.split_whitespace().collect()
        };
        if fields.len() < 7 {
            continue;
        }
        let domain = fields[0].trim();
        let include_subdomains = fields[1].eq_ignore_ascii_case("TRUE");
        let path = fields[2].trim();
        let secure = fields[3].eq_ignore_ascii_case("TRUE");
        let expires = fields[4].trim().parse::<f64>().ok();
        let name = fields[5].trim();
        let value = fields[6..].join("\t").trim().to_string();
        if name.is_empty() {
            continue;
        }
        let domain = if include_subdomains && !domain.starts_with('.') && !domain.is_empty() {
            format!(".{domain}")
        } else {
            domain.to_string()
        };
        out.push(CookieData {
            name: name.to_string(),
            value,
            domain,
            path: if path.is_empty() {
                "/".into()
            } else {
                path.to_string()
            },
            secure,
            http_only,
            expires: expires.filter(|e| *e > 0.0),
            same_site: None,
        });
    }
    out
}

pub fn parse_json(text: &str) -> Result<CookieFile> {
    let value: Value = serde_json::from_str(text).context("invalid cookie JSON")?;
    let mut file = CookieFile::default();
    let array = if let Some(arr) = value.as_array() {
        arr
    } else if let Some(arr) = value.get("cookies").and_then(Value::as_array) {
        file.user_agent = value
            .get("userAgent")
            .or_else(|| value.get("user_agent"))
            .and_then(Value::as_str)
            .map(str::to_string);
        arr
    } else if value.get("name").is_some() {
        std::slice::from_ref(&value)
    } else {
        return Err(anyhow!(
            "cookie JSON must be an array, a Playwright storage-state object, or a single cookie"
        ));
    };

    for item in array {
        let mut cookie: CookieData = serde_json::from_value(item.clone())
            .with_context(|| format!("invalid cookie object: {item}"))?;
        if cookie.name.is_empty() {
            continue;
        }
        if cookie.path.is_empty() {
            cookie.path = "/".into();
        }
        if cookie.domain.is_empty()
            && let Some(url) = item.get("url").and_then(Value::as_str)
            && let Ok(parsed) = Url::parse(url)
        {
            if let Some(host) = parsed.host_str() {
                cookie.domain = host.to_string();
            }
            cookie.path = parsed.path().to_string();
        }
        if let Some(session) = item.get("session").and_then(Value::as_bool)
            && session
        {
            cookie.expires = None;
        }
        if let Some(ss) = &cookie.same_site {
            let normalized = ss.to_ascii_lowercase();
            if normalized.contains("no_restriction") {
                cookie.same_site = Some("None".into());
            } else if normalized.contains("unspecified") {
                cookie.same_site = None;
            }
        }
        file.cookies.push(cookie);
    }
    Ok(file)
}

pub fn load_cookie_file(path: &Path) -> Result<CookieFile> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("unable to read cookie file {}", path.display()))?;
    if text.trim_start().starts_with('{') || text.trim_start().starts_with('[') {
        parse_json(&text).with_context(|| format!("unable to parse cookie JSON {}", path.display()))
    } else {
        let cookies = parse_netscape(&text);
        if cookies.is_empty() {
            return Err(anyhow!(
                "no cookies found in {} (expected Netscape cookies.txt or JSON)",
                path.display()
            ));
        }
        Ok(CookieFile {
            cookies,
            user_agent: None,
        })
    }
}

fn same_site(value: &str) -> Option<SameSite> {
    match value.to_ascii_lowercase().as_str() {
        "none" | "no_restriction" | "norestriction" => Some(SameSite::None),
        "lax" => Some(SameSite::Lax),
        "strict" => Some(SameSite::Strict),
        _ => None,
    }
}

pub fn build_cookie(c: &CookieData, fallback_domain: &str) -> Option<Cookie<'static>> {
    if c.name.trim().is_empty() {
        return None;
    }
    if let Some(exp) = c.expires
        && exp > 0.0
        && exp < OffsetDateTime::now_utc().unix_timestamp() as f64
    {
        return None;
    }
    let domain = c.domain.trim().trim_start_matches('.');
    let domain = if domain.is_empty() {
        fallback_domain
    } else {
        domain
    };
    let mut builder = Cookie::build((c.name.clone(), c.value.clone()))
        .path(if c.path.is_empty() {
            "/".to_string()
        } else {
            c.path.clone()
        })
        .secure(c.secure)
        .http_only(c.http_only);
    if !domain.is_empty() {
        builder = builder.domain(domain.to_string());
    }
    if let Some(exp) = c.expires
        && exp > 0.0
        && let Ok(dt) = OffsetDateTime::from_unix_timestamp(exp as i64)
    {
        builder = builder.expires(dt);
    }
    if let Some(ss) = c.same_site.as_deref().and_then(same_site) {
        builder = builder.same_site(ss);
    }
    Some(builder.build())
}

pub fn apply_to_jar(jar: &Jar, cookies: &[CookieData], fallback_url: &str) {
    let fallback_domain = Url::parse(fallback_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_default();
    for c in cookies {
        if let Some(cookie) = build_cookie(c, &fallback_domain) {
            let scope = c.scope_url(fallback_url);
            jar.add(cookie, scope);
        }
    }
}

pub fn cookie_header(cookies: &[CookieData], url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    let host = url.host_str()?;
    let path = url.path();
    let https = url.scheme() == "https";
    let now = OffsetDateTime::now_utc().unix_timestamp() as f64;
    let values: Vec<String> = cookies
        .iter()
        .filter(|c| {
            if let Some(exp) = c.expires
                && exp > 0.0
                && exp < now
            {
                return false;
            }
            if c.secure && !https {
                return false;
            }
            if c.domain.trim().is_empty() {
                return false;
            }
            crate::util::host_matches(host, &c.domain) && crate::util::path_matches(path, &c.path)
        })
        .map(|c| format!("{}={}", c.name, c.value))
        .collect();
    if values.is_empty() {
        None
    } else {
        Some(values.join("; "))
    }
}

pub fn merge_cookies(target: &mut Vec<CookieData>, incoming: impl IntoIterator<Item = CookieData>) {
    for cookie in incoming {
        let key = (
            cookie.name.to_ascii_lowercase(),
            cookie.domain.to_ascii_lowercase(),
            cookie.path.clone(),
        );
        if let Some(existing) = target.iter_mut().find(|c| {
            (
                c.name.to_ascii_lowercase(),
                c.domain.to_ascii_lowercase(),
                c.path.clone(),
            ) == key
        }) {
            *existing = cookie;
        } else {
            target.push(cookie);
        }
    }
}

pub fn jar_cookies(jar: &Arc<Jar>) -> Vec<CookieData> {
    jar.get_all()
        .map(|c| {
            let rendered = c.to_string().to_ascii_lowercase();
            let same_site = if rendered.contains("samesite=strict") {
                Some("Strict".to_string())
            } else if rendered.contains("samesite=lax") {
                Some("Lax".to_string())
            } else if rendered.contains("samesite=none") {
                Some("None".to_string())
            } else {
                None
            };
            CookieData {
                name: c.name().to_string(),
                value: c.value().to_string(),
                domain: c.domain().unwrap_or("").to_string(),
                path: c.path().unwrap_or("/").to_string(),
                secure: c.secure(),
                http_only: c.http_only(),
                expires: c
                    .expires()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs_f64())
                    .filter(|e| *e > 0.0),
                same_site,
            }
        })
        .collect()
}

pub fn save_cookie_file(path: &Path, cookies: &[CookieData], user_agent: &str) -> Result<()> {
    let active = prune_expired(cookies.to_vec());
    if active.is_empty() {
        return Err(anyhow!(
            "refusing to overwrite a cookie file with an empty cookie jar"
        ));
    }
    let file = CookieFile {
        cookies: active,
        user_agent: Some(user_agent.to_string()),
    };
    let json = serde_json::to_vec_pretty(&file)?;
    crate::util::atomic_write(path, &json)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Session cookies are credentials.
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn netscape_with_httponly() {
        let text = "# Netscape HTTP Cookie File\n\
#HttpOnly_.vx-underground.org\tTRUE\t/\tTRUE\t1893456000\tcf_clearance\tabc123\n\
.vx-underground.org\tTRUE\t/\tTRUE\t0\t__cf_bm\tsome value\n";
        let cookies = parse_netscape(text);
        assert_eq!(cookies.len(), 2);
        assert_eq!(cookies[0].name, "cf_clearance");
        assert!(cookies[0].http_only);
        assert_eq!(cookies[0].domain, ".vx-underground.org");
        assert_eq!(cookies[1].expires, None);
    }

    #[test]
    fn json_array_and_playwright() {
        let arr = r#"[{"name":"cf_clearance","value":"v","domain":".vx-underground.org","path":"/","secure":true,"httpOnly":true,"expirationDate":1893456000}]"#;
        let file = parse_json(arr).unwrap();
        assert_eq!(file.cookies.len(), 1);
        assert_eq!(file.cookies[0].expires, Some(1893456000.0));

        let state = r#"{"cookies":[{"name":"a","value":"b","domain":"papers.vx-underground.org","path":"/","expires":-1}],"userAgent":"UA"}"#;
        let file = parse_json(state).unwrap();
        assert_eq!(file.user_agent.as_deref(), Some("UA"));
        assert_eq!(file.cookies[0].name, "a");
    }

    #[test]
    fn header_building() {
        let cookies = vec![
            CookieData {
                name: "cf_clearance".into(),
                value: "x".into(),
                domain: ".vx-underground.org".into(),
                path: "/".into(),
                secure: true,
                http_only: true,
                expires: None,
                same_site: None,
            },
            CookieData {
                name: "other".into(),
                value: "y".into(),
                domain: ".example.com".into(),
                path: "/".into(),
                secure: true,
                http_only: false,
                expires: None,
                same_site: None,
            },
        ];
        let header = cookie_header(&cookies, "https://papers.vx-underground.org/papers/").unwrap();
        assert_eq!(header, "cf_clearance=x");
    }

    #[test]
    fn raw_header() {
        let cookies = parse_cookie_header("cf_clearance=abc; foo=bar", ".vx-underground.org");
        assert_eq!(cookies.len(), 2);
        assert_eq!(cookies[0].value, "abc");
    }

    #[test]
    fn empty_cookie_file_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cookies.json");
        std::fs::write(&path, "keep me").unwrap();
        assert!(save_cookie_file(&path, &[], "UA").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "keep me");
    }
}
