use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::ops::Range;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::LoadedBackendProduct;
use crate::content_digest::CompilationCacheKey;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    dev: u64,
    ino: u64,
    len: u64,
    mtime: i64,
    mtime_ns: i64,
    ctime: i64,
    ctime_ns: i64,
}

impl Stamp {
    fn new(metadata: Metadata) -> io::Result<Self> {
        if !metadata.is_file() {
            return Err(unavailable());
        }
        Ok(Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
            len: metadata.len(),
            mtime: metadata.mtime(),
            mtime_ns: metadata.mtime_nsec(),
            ctime: metadata.ctime(),
            ctime_ns: metadata.ctime_nsec(),
        })
    }

    fn record(self, key: &mut CompilationCacheKey) {
        for value in [self.dev, self.ino, self.len] {
            key.field(b"file-identity", &value.to_be_bytes());
        }
        for value in [self.mtime, self.mtime_ns, self.ctime, self.ctime_ns] {
            key.field(b"file-time", &value.to_be_bytes());
        }
    }
}

struct Mapping<'a> {
    end: usize,
    dev: u64,
    ino: u64,
    path: &'a [u8],
    executable: bool,
}

#[derive(PartialEq, Eq)]
struct Image {
    path: PathBuf,
    stamp: Stamp,
}

#[derive(PartialEq, Eq)]
pub(super) struct Images {
    // Loader order is observable through symbol resolution.
    images: Vec<Image>,
    vdso: Option<[u8; 32]>,
    loader_settings: BTreeMap<OsString, OsString>,
    epoch: (u64, u64),
}

impl Images {
    pub(super) fn capture() -> io::Result<Self> {
        let loader_settings: BTreeMap<_, _> = std::env::vars_os()
            .filter(|(key, _)| key.as_bytes().starts_with(b"LD_") || key == "GLIBC_TUNABLES")
            .collect();
        // A separate glibc audit namespace may rewrite symbol resolution.
        // Secure loader mode can erase settings before main sees them.
        // SAFETY: getauxval reads the process's immutable auxiliary vector.
        if loader_settings.contains_key(OsStr::new("LD_AUDIT"))
            || unsafe { libc::getauxval(libc::AT_SECURE) } != 0
        {
            return Err(unavailable());
        }

        struct Census {
            headers: Vec<usize>,
            code: Vec<Range<usize>>,
            page: usize,
            epoch: Option<(u64, u64)>,
        }
        let mut census = Census {
            headers: Vec::new(),
            code: Vec::new(),
            epoch: None,
            // SAFETY: sysconf has no pointer arguments.
            page: usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) })
                .map_err(|_| unavailable())?,
        };
        if !census.page.is_power_of_two() {
            return Err(unavailable());
        }
        unsafe extern "C" fn image(
            info: *mut libc::dl_phdr_info,
            size: usize,
            census: *mut libc::c_void,
        ) -> libc::c_int {
            // SAFETY: dl_iterate_phdr supplies a live entry and the matching
            // data pointer belongs exclusively to this synchronous traversal.
            let (info, census) = unsafe { (&*info, &mut *census.cast::<Census>()) };
            if size < epoch_size() || info.dlpi_phdr.is_null() || info.dlpi_phnum == 0 {
                return 1;
            }
            census.epoch.get_or_insert((info.dlpi_adds, info.dlpi_subs));
            census.headers.push(info.dlpi_phdr as usize);
            // SAFETY: the loader owns dlpi_phnum readable program headers
            // during this callback.
            let headers =
                unsafe { std::slice::from_raw_parts(info.dlpi_phdr, usize::from(info.dlpi_phnum)) };
            let page_mask = census.page - 1;
            for header in headers {
                if header.p_type != libc::PT_LOAD || header.p_flags & libc::PF_X == 0 {
                    continue;
                }
                let Some(start) = (info.dlpi_addr as usize).checked_add(header.p_vaddr as usize)
                else {
                    return 1;
                };
                let Some(end) = start
                    .checked_add(header.p_memsz as usize)
                    .and_then(|end| end.checked_add(page_mask))
                else {
                    return 1;
                };
                census.code.push((start & !page_mask)..(end & !page_mask));
            }
            0
        }
        // SAFETY: the callback stores only ranges and addresses in this live census.
        let result =
            unsafe { libc::dl_iterate_phdr(Some(image), (&mut census as *mut Census).cast()) };
        if result != 0 || census.headers.is_empty() {
            return Err(unavailable());
        }
        let epoch = census.epoch.ok_or_else(unavailable)?;
        census.code.sort_unstable_by_key(|range| range.start);

        let raw = fs::read("/proc/self/maps")?;
        let mut mappings = BTreeMap::new();
        for line in raw
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
        {
            let mut columns = line.splitn(6, |byte| *byte == b' ');
            let extent = columns.next().ok_or_else(unavailable)?;
            let permissions = columns.next().ok_or_else(unavailable)?;
            let _offset = columns.next().ok_or_else(unavailable)?;
            let device = columns.next().ok_or_else(unavailable)?;
            let inode = columns.next().ok_or_else(unavailable)?;
            let path = columns.next().unwrap_or_default().trim_ascii_start();
            let (start, end) = pair(extent, b'-')?;
            let (major, minor) = pair(device, b':')?;
            let dev = libc::makedev(
                major.try_into().map_err(|_| unavailable())?,
                minor.try_into().map_err(|_| unavailable())?,
            );
            let ino = std::str::from_utf8(inode)
                .ok()
                .and_then(|value| value.parse().ok())
                .ok_or_else(unavailable)?;
            mappings.insert(
                start,
                Mapping {
                    end,
                    dev,
                    ino,
                    path,
                    executable: permissions.get(2) == Some(&b'x'),
                },
            );
        }

        // A namespace absent from dl_iterate_phdr can still have executable
        // mappings. Refuse to assign it the identity of the visible census.
        for (&start, mapping) in &mappings {
            if mapping.executable
                && mapping.path != b"[vsyscall]"
                && census.code[..census.code.partition_point(|range| range.start <= start)]
                    .last()
                    .is_none_or(|range| mapping.end > range.end)
            {
                return Err(unavailable());
            }
        }

        let mut images = Vec::with_capacity(census.headers.len());
        let mut vdso = None;
        // SAFETY: getauxval reads the process auxiliary vector.
        let vdso_base = unsafe { libc::getauxval(libc::AT_SYSINFO_EHDR) } as usize;
        for address in census.headers {
            let (&start, mapping) = mappings
                .range(..=address)
                .next_back()
                .filter(|(_, mapping)| address < mapping.end)
                .ok_or_else(unavailable)?;
            if mapping.path == b"[vdso]" {
                let length = mapping.end - start;
                if vdso_base != start || vdso.is_some() || length > 1024 * 1024 {
                    return Err(unavailable());
                }
                let mut bytes = vec![0; length];
                File::open("/proc/self/mem")?.read_exact_at(&mut bytes, start as u64)?;
                vdso = Some(Sha256::digest(bytes).into());
                continue;
            }
            if mapping.ino == 0
                || !mapping.path.starts_with(b"/")
                || mapping.path.contains(&b'\\')
                || mapping.path.ends_with(b" (deleted)")
            {
                return Err(unavailable());
            }
            // Use the executing inode for the main image. Loader dependencies
            // must match the inode attested by their ELF header mapping.
            let path = if images.is_empty() {
                PathBuf::from("/proc/self/exe")
            } else {
                PathBuf::from(OsStr::from_bytes(mapping.path))
            };
            let stamp = Stamp::new(fs::metadata(&path)?)?;
            if (stamp.dev, stamp.ino) != (mapping.dev, mapping.ino) {
                return Err(unavailable());
            }
            images.push(Image { path, stamp });
        }
        if images.is_empty() || (vdso_base != 0) != vdso.is_some() {
            return Err(unavailable());
        }
        Ok(Self {
            images,
            vdso,
            loader_settings,
            epoch,
        })
    }

    pub(super) fn token(&self) -> [u8; 32] {
        let mut key = CompilationCacheKey::new(b"molt-host-image-observation-v1");
        for image in &self.images {
            image.stamp.record(&mut key);
        }
        self.record_loader(&mut key);
        key.finish_bytes()
    }

    fn record_loader(&self, key: &mut CompilationCacheKey) {
        if let Some(vdso) = &self.vdso {
            key.field(b"vdso", vdso);
        }
        for (name, value) in &self.loader_settings {
            key.field(b"loader-setting", name.as_bytes());
            key.field(b"value", value.as_bytes());
        }
    }

    pub(super) fn still_current(&self) -> bool {
        self.current().is_ok()
    }

    /// Why these images no longer describe the running process, if they do not.
    pub(super) fn current(&self) -> Result<(), &'static str> {
        if epoch_now() != Some(self.epoch) {
            return Err("the loaded image list changed");
        }
        if !self.images.iter().all(|image| {
            fs::metadata(&image.path)
                .and_then(Stamp::new)
                .is_ok_and(|stamp| stamp == image.stamp)
        }) {
            return Err("a loaded image file changed");
        }
        Ok(())
    }

    pub(super) fn matches_executable(&self, path: &Path) -> bool {
        fs::metadata(path)
            .and_then(Stamp::new)
            .is_ok_and(|stamp| stamp == self.images[0].stamp)
    }

    pub(super) fn verify_content(self) -> io::Result<LoadedBackendProduct> {
        let mut key = CompilationCacheKey::new(b"molt-loaded-backend-product-v1");
        for image in &self.images {
            let mut file = File::open(&image.path)?;
            if Stamp::new(file.metadata()?)? != image.stamp {
                return Err(unavailable());
            }
            let mut digest = Sha256::new();
            let mut buffer = [0u8; 64 * 1024];
            loop {
                let read = file.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                digest.update(&buffer[..read]);
            }
            if Stamp::new(file.metadata()?)? != image.stamp {
                return Err(unavailable());
            }
            key.field(b"mapped-image", &digest.finalize());
        }
        if let Some(vdso) = self.vdso {
            key.field(b"vdso", &vdso);
        }
        if !self.still_current() {
            return Err(unavailable());
        }
        Ok(LoadedBackendProduct {
            identity: key.finish_bytes(),
            observation: self,
            revoked: Default::default(),
        })
    }
}

fn epoch_size() -> usize {
    std::mem::offset_of!(libc::dl_phdr_info, dlpi_subs) + std::mem::size_of::<u64>()
}

fn epoch_now() -> Option<(u64, u64)> {
    unsafe extern "C" fn capture(
        info: *mut libc::dl_phdr_info,
        size: usize,
        data: *mut libc::c_void,
    ) -> libc::c_int {
        if size >= epoch_size() {
            // SAFETY: the loader supplied at least the extent of both counters,
            // and data points to our live result slot.
            unsafe {
                *data.cast::<Option<(u64, u64)>>() = Some(((*info).dlpi_adds, (*info).dlpi_subs));
            }
        }
        1
    }
    let mut epoch = None;
    // SAFETY: the callback writes only to the synchronous result slot.
    unsafe {
        libc::dl_iterate_phdr(
            Some(capture),
            (&mut epoch as *mut Option<(u64, u64)>).cast(),
        )
    };
    epoch
}

fn pair(input: &[u8], separator: u8) -> io::Result<(usize, usize)> {
    let parse = |value: &[u8]| {
        std::str::from_utf8(value)
            .ok()
            .and_then(|value| usize::from_str_radix(value, 16).ok())
            .ok_or_else(unavailable)
    };
    let at = input
        .iter()
        .position(|byte| *byte == separator)
        .ok_or_else(unavailable)?;
    Ok((parse(&input[..at])?, parse(&input[at + 1..])?))
}

fn unavailable() -> io::Error {
    io::Error::other("kernel and loader cannot identify the same host image")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use std::process::Command;

    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "private self-executing test probe marker, not a backend setting"
    )]
    fn loaded_product_ignores_the_installation_and_binds_image_bytes() {
        const CHILD: &str = "MOLT_TEST_LOADED_PRODUCT_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let product = crate::backend_product::BackendProductContext::default()
                .loaded()
                .unwrap()
                .expect("running image custody");
            std::fs::write(std::env::var_os(CHILD).unwrap(), product.identity()).unwrap();
            return;
        }

        let exe = std::env::current_exe().unwrap();
        let dir = std::env::temp_dir().join(format!("molt-product-bytes-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let copy = dir.join("backend");
        let output = dir.join("identity");
        fs::copy(&exe, &copy).unwrap();
        let identity = |path: &Path| {
            let child = Command::new(path)
                .arg("--exact")
                .arg("backend_product::linux::tests::loaded_product_ignores_the_installation_and_binds_image_bytes")
                .env(CHILD, &output)
                .output()
                .unwrap();
            assert!(
                child.status.success(),
                "{}",
                String::from_utf8_lossy(&child.stdout)
            );
            let identity = fs::read(&output).unwrap();
            fs::remove_file(&output).unwrap();
            identity
        };
        let original = identity(&exe);
        assert_eq!(original, identity(&copy));
        File::options()
            .append(true)
            .open(&copy)
            .unwrap()
            .write_all(b"changed")
            .unwrap();
        assert_ne!(original, identity(&copy));
        fs::remove_dir_all(dir).unwrap();
    }

    /// A loader dependency is part of the product: the same bytes at another
    /// path reuse it, and changed bytes at that path do not.
    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "private self-executing test probe marker, not a backend setting"
    )]
    fn loaded_product_binds_dependency_bytes_not_their_location() {
        const CHILD: &str = "MOLT_TEST_LOADED_DEPENDENCY_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let product = crate::backend_product::BackendProductContext::default()
                .loaded()
                .unwrap()
                .expect("running image custody");
            std::fs::write(std::env::var_os(CHILD).unwrap(), product.identity()).unwrap();
            return;
        }

        // A loader-searched dependency of this test image, never the loader.
        let maps = fs::read_to_string("/proc/self/maps").unwrap();
        let dependency = ["libgcc_s.so.1", "libc.so.6"]
            .into_iter()
            .find_map(|soname| {
                maps.lines()
                    .filter_map(|line| line.split_whitespace().nth(5))
                    .find(|path| path.ends_with(&format!("/{soname}")))
                    .map(PathBuf::from)
            })
            .expect("a mapped libgcc_s or libc");
        let soname = dependency.file_name().unwrap().to_owned();
        let dir = std::env::temp_dir().join(format!("molt-product-dep-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let output = dir.join("identity");
        let exe = std::env::current_exe().unwrap();
        let identity = |library_path: Option<&Path>| {
            let mut command = Command::new(&exe);
            command
                .arg("--exact")
                .arg("backend_product::linux::tests::loaded_product_binds_dependency_bytes_not_their_location")
                .env(CHILD, &output);
            if let Some(path) = library_path {
                command.env("LD_LIBRARY_PATH", path);
            }
            let child = command.output().unwrap();
            assert!(
                child.status.success(),
                "{}{}",
                String::from_utf8_lossy(&child.stdout),
                String::from_utf8_lossy(&child.stderr)
            );
            let identity = fs::read(&output).unwrap();
            fs::remove_file(&output).unwrap();
            identity
        };
        let original = identity(None);
        let relocated = dir.join("relocated");
        fs::create_dir(&relocated).unwrap();
        fs::copy(&dependency, relocated.join(&soname)).unwrap();
        assert_eq!(
            original,
            identity(Some(&relocated)),
            "the same dependency bytes at another path keep the product"
        );
        let changed = dir.join("changed");
        fs::create_dir(&changed).unwrap();
        fs::copy(&dependency, changed.join(&soname)).unwrap();
        File::options()
            .append(true)
            .open(changed.join(&soname))
            .unwrap()
            .write_all(b"changed")
            .unwrap();
        assert_ne!(
            original,
            identity(Some(&changed)),
            "changed dependency bytes are another product"
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
