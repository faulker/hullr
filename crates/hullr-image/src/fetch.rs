//! Plain HTTP(S) downloads, used by `ADD <url>`.

use crate::registry::http_client;
use hullr_core::{Context, Error, Result};
use std::io::Write;
use std::path::Path;

/// Download `url` to `dest`, following redirects. Returns the server's
/// `Last-Modified` as unix seconds, when it sent a valid one.
pub async fn download(url: &str, dest: &Path) -> Result<Option<u64>> {
    let client = http_client(reqwest::redirect::Policy::limited(10))?;
    let err = |e: reqwest::Error| Error::Build(format!("download {url}: {e}"));
    let mut r = client.get(url).send().await.map_err(err)?;
    if !r.status().is_success() {
        return Err(Error::Build(format!("download {url}: server answered {}", r.status())));
    }
    let modified = r.headers().get("last-modified").and_then(|v| v.to_str().ok()).and_then(parse_http_date);
    let mut f = std::io::BufWriter::new(std::fs::File::create(dest).context(format!("create {}", dest.display()))?);
    while let Some(chunk) = r.chunk().await.map_err(err)? {
        f.write_all(&chunk)?;
    }
    f.flush()?;
    Ok(modified)
}

/// `Tue, 15 Nov 1994 08:12:31 GMT` to unix seconds.
fn parse_http_date(s: &str) -> Option<u64> {
    let f: Vec<&str> = s.split_whitespace().collect();
    let [_, day, month, year, time, "GMT"] = f.as_slice() else { return None };
    let months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let m = months.iter().position(|x| x == month)? + 1;
    let day: u32 = day.parse().ok()?;
    let year: u32 = year.parse().ok()?;
    let t = crate::timefmt::parse_rfc3339(&format!("{year:04}-{m:02}-{day:02}T{time}Z"))?;
    u64::try_from(t).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_dates() {
        assert_eq!(parse_http_date("Tue, 15 Nov 1994 08:12:31 GMT"), Some(784887151));
        assert_eq!(parse_http_date("yesterday"), None);
        assert_eq!(parse_http_date("Tue, 15 Foo 1994 08:12:31 GMT"), None);
    }
}
