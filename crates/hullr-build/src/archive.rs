//! `ADD` archive detection and extraction: tar, optionally compressed with
//! gzip, bzip2, xz or zstd. Every path is resolved inside the rootfs, so an
//! archive cannot write outside it.

use crate::fsutil::{clean_abs, resolve_in_root, unsafe_lchown};
use hullr_core::{Context, Error, Result};
use std::fs::File;
use std::io::{BufReader, Read};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};

/// A path written by the extraction, with the owner the archive recorded.
pub struct Extracted {
    pub path: PathBuf,
    pub owner: (u32, u32),
}

/// A decompressed view of `p`, chosen by its magic bytes.
fn open(p: &Path) -> std::io::Result<Box<dyn Read>> {
    let mut head = Vec::new();
    File::open(p)?.take(6).read_to_end(&mut head)?;
    let f = BufReader::new(File::open(p)?);
    Ok(match head.as_slice() {
        [0x1f, 0x8b, ..] => Box::new(flate2::read::MultiGzDecoder::new(f)),
        [b'B', b'Z', b'h', ..] => Box::new(bzip2::read::MultiBzDecoder::new(f)),
        [0x28, 0xb5, 0x2f, 0xfd, ..] => Box::new(zstd::stream::read::Decoder::new(f)?),
        [0xfd, b'7', b'z', b'X', b'Z', 0] => Box::new(xz_reader(f)?),
        _ => Box::new(f),
    })
}

/// Stream an xz file: the decoder only writes to a sink, so it runs on its
/// own thread and the far end of a socket pair is read. Dropping the reader
/// makes the decoder's writes fail, which ends the thread.
fn xz_reader(mut f: BufReader<File>) -> std::io::Result<impl Read> {
    use std::os::unix::net::UnixStream;
    struct Joined(UnixStream, Option<std::thread::JoinHandle<std::io::Result<()>>>);
    impl Read for Joined {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.0.read(buf)?;
            if n == 0 && !buf.is_empty() {
                if let Some(h) = self.1.take() {
                    h.join().map_err(|_| std::io::Error::other("xz decoder panicked"))??;
                }
            }
            Ok(n)
        }
    }
    let (ours, theirs) = UnixStream::pair()?;
    let h = std::thread::spawn(move || {
        let mut w = std::io::BufWriter::with_capacity(64 * 1024, theirs);
        lzma_rs::xz_decompress(&mut f, &mut w).map_err(|e| std::io::Error::other(format!("xz: {e:?}")))?;
        std::io::Write::flush(&mut w)
    });
    Ok(Joined(ours, Some(h)))
}

/// Is `p` a (possibly compressed) tar with at least one entry?
pub fn is_tar(p: &Path) -> bool {
    let Ok(r) = open(p) else { return false };
    let mut a = tar::Archive::new(r);
    let ok = matches!(a.entries().map(|mut e| e.next().map(|x| x.is_ok())), Ok(Some(true)));
    ok
}

/// Extract `p` into container directory `dest` (absolute) under `root`.
pub fn extract(p: &Path, root: &Path, dest: &str) -> Result<Vec<Extracted>> {
    let bad = |e: std::io::Error| Error::Build(format!("extract {}: {e}", p.display()));
    let mut a = tar::Archive::new(open(p).map_err(bad)?);
    let mut out = Vec::new();
    // Directory modes are set last, so read-only directories can be filled.
    let mut dir_modes: Vec<(PathBuf, u32)> = Vec::new();
    for e in a.entries().map_err(bad)? {
        let mut e = e.map_err(bad)?;
        let raw = e.path().map_err(bad)?.to_string_lossy().into_owned();
        if raw.split('/').any(|c| c == "..") {
            return Err(Error::Build(format!("extract {}: entry '{raw}' leaves the destination", p.display())));
        }
        let kind = e.header().entry_type();
        if kind.is_pax_global_extensions() {
            continue;
        }
        let abs = clean_abs(&format!("{dest}/{raw}"));
        let rel = clean_abs(&raw);
        let mode = e.header().mode().unwrap_or(0o644) & 0o7777;
        let owner = (e.header().uid().unwrap_or(0) as u32, e.header().gid().unwrap_or(0) as u32);
        if rel == "/" {
            continue;
        }
        if kind.is_dir() {
            let t = resolve_in_root(root, &abs, true)?;
            std::fs::create_dir_all(&t).context(format!("create {}", t.display()))?;
            dir_modes.push((t.clone(), mode));
            out.push(Extracted { path: t, owner });
            continue;
        }
        let (parent, name) = abs.rsplit_once('/').unwrap_or(("", &abs));
        let parent = resolve_in_root(root, parent, true)?;
        std::fs::create_dir_all(&parent).context(format!("create {}", parent.display()))?;
        let t = parent.join(name);
        match std::fs::symlink_metadata(&t) {
            Ok(md) if md.is_dir() => std::fs::remove_dir_all(&t)?,
            Ok(_) => std::fs::remove_file(&t)?,
            Err(_) => {}
        }
        if kind.is_symlink() {
            let link = e.link_name().map_err(bad)?.unwrap_or_default().into_owned();
            symlink(link, &t).context(format!("symlink {}", t.display()))?;
        } else if kind.is_hard_link() {
            let link = e.link_name().map_err(bad)?.unwrap_or_default().to_string_lossy().into_owned();
            if link.split('/').any(|c| c == "..") {
                return Err(Error::Build(format!("extract {}: link '{raw}' leaves the destination", p.display())));
            }
            let src = resolve_in_root(root, &clean_abs(&format!("{dest}/{link}")), false)?;
            std::fs::hard_link(&src, &t).context(format!("hard link {}", t.display()))?;
        } else if kind.is_file() || kind.is_contiguous() || kind.is_gnu_sparse() {
            let mut f = File::create(&t).context(format!("create {}", t.display()))?;
            std::io::copy(&mut e, &mut f).map_err(bad)?;
            f.set_permissions(std::fs::Permissions::from_mode(mode))?;
            if let Ok(m) = e.header().mtime() {
                let _ = f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(m));
            }
        } else if kind.is_fifo() || kind.is_character_special() || kind.is_block_special() {
            let (bits, dev) = if kind.is_fifo() {
                (libc::S_IFIFO, 0)
            } else {
                let (ma, mi) = (
                    e.header().device_major().ok().flatten().unwrap_or(0),
                    e.header().device_minor().ok().flatten().unwrap_or(0),
                );
                let b = if kind.is_block_special() { libc::S_IFBLK } else { libc::S_IFCHR };
                (b, libc::makedev(ma as _, mi as _))
            };
            use std::os::unix::ffi::OsStrExt;
            let c = std::ffi::CString::new(t.as_os_str().as_bytes()).map_err(|_| Error::Build("nul in path".into()))?;
            // SAFETY: c is a valid NUL-terminated path for the call.
            if unsafe { libc::mknod(c.as_ptr(), bits | mode as libc::mode_t, dev) } != 0 {
                return Err(bad(std::io::Error::last_os_error()));
            }
        } else {
            continue;
        }
        out.push(Extracted { path: t, owner });
    }
    // Deepest first is not needed: chmod does not affect our own access order
    // once everything has been written.
    for (d, m) in dir_modes.into_iter().rev() {
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(m))?;
    }
    Ok(out)
}

/// Give `path` the recorded owner (needs root).
pub fn chown(path: &Path, owner: (u32, u32)) -> Result<()> {
    unsafe_lchown(path, owner.0, owner.1).map_err(|e| Error::Build(format!("chown {}: {e}", path.display())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// Tar with one file, plus whatever `f` adds.
    fn tar_bytes(f: impl FnOnce(&mut tar::Builder<Vec<u8>>)) -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_gnu();
        h.set_size(2);
        h.set_mode(0o640);
        h.set_uid(7);
        h.set_gid(8);
        h.set_mtime(1000);
        b.append_data(&mut h, "pkg/f", &b"hi"[..]).unwrap();
        f(&mut b);
        b.into_inner().unwrap()
    }

    /// Append an entry whose name is written raw, so `..` is kept.
    fn raw_entry(b: &mut tar::Builder<Vec<u8>>, name: &str, kind: tar::EntryType, link: &str, data: &[u8]) {
        let mut h = tar::Header::new_old();
        h.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        h.as_old_mut().linkname[..link.len()].copy_from_slice(link.as_bytes());
        h.set_entry_type(kind);
        h.set_mode(0o644);
        h.set_size(data.len() as u64);
        h.set_cksum();
        b.append(&h, data).unwrap();
    }

    #[test]
    fn every_compression_extracts() {
        let plain = tar_bytes(|_| {});
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), Default::default());
        gz.write_all(&plain).unwrap();
        let mut bz = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::best());
        bz.write_all(&plain).unwrap();
        let mut xz = Vec::new();
        lzma_rs::xz_compress(&mut &plain[..], &mut xz).unwrap();
        for (name, data) in [
            ("plain", plain.clone()),
            ("gz", gz.finish().unwrap()),
            ("bz2", bz.finish().unwrap()),
            ("xz", xz),
            ("zst", zstd::encode_all(&plain[..], 1).unwrap()),
        ] {
            let t = tempfile::tempdir().unwrap();
            let p = t.path().join("a");
            std::fs::write(&p, data).unwrap();
            assert!(is_tar(&p), "{name}");
            let root = t.path().join("root");
            std::fs::create_dir(&root).unwrap();
            let got = extract(&p, &root, "/d").unwrap();
            let f = root.join("d/pkg/f");
            assert_eq!(std::fs::read_to_string(&f).unwrap(), "hi", "{name}");
            assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o640);
            assert!(got.iter().any(|e| e.path == f && e.owner == (7, 8)), "{name}");
        }
    }

    #[test]
    fn not_archives() {
        let t = tempfile::tempdir().unwrap();
        for data in [&b""[..], b"hello", &[0u8; 2048], b"BZh not really", &[0x1f, 0x8b, 1, 2, 3]] {
            let p = t.path().join("x");
            std::fs::write(&p, data).unwrap();
            assert!(!is_tar(&p));
        }
    }

    #[test]
    fn entries_cannot_leave_the_root() {
        use tar::EntryType as T;
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("root");
        std::fs::create_dir(&root).unwrap();
        let run = |bytes: Vec<u8>| {
            let p = t.path().join("a.tar");
            std::fs::write(&p, bytes).unwrap();
            extract(&p, &root, "/d")
        };
        assert!(run(tar_bytes(|b| raw_entry(b, "../../evil", T::Regular, "", b"x"))).is_err());
        assert!(run(tar_bytes(|b| raw_entry(b, "l", T::Link, "../../a.tar", b""))).is_err());
        // A symlink pointing outside is followed inside the root only.
        let host = t.path().to_str().unwrap().to_string();
        assert!(host.len() < 90, "fits a tar link name");
        run(tar_bytes(|b| {
            raw_entry(b, "out", T::Symlink, &host, b"");
            raw_entry(b, "out/evil", T::Regular, "", b"x");
            raw_entry(b, "/abs", T::Regular, "", b"x");
        }))
        .unwrap();
        assert!(!t.path().join("evil").exists());
        assert!(root.join(host.trim_start_matches('/')).join("evil").exists());
        assert!(root.join("d/abs").exists());
    }
}
