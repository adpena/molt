//! macOS: dyld owns one image namespace. Index 0 is the main executable;
//! every image dyld loads, inserted or opened, appears in its list. Shared
//! cache images have no file of their own: the cache UUID names their bytes.
//! A file-backed image is attested by comparing its mapped Mach-O header and
//! load commands, which dyld maps read-only from the file, with the same
//! extent of the file slice whose bytes are hashed.

use std::collections::BTreeMap;
use std::ffi::{CStr, OsString};
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::LoadedBackendProduct;
use crate::content_digest::CompilationCacheKey;

const MH_MAGIC_64: u32 = 0xfeed_facf;
const MH_DYLIB_IN_CACHE: u32 = 0x8000_0000;
const FAT_MAGIC: u32 = 0xcafe_babe;
const FAT_MAGIC_64: u32 = 0xcafe_babf;
const CPU_SUBTYPE_MASK: u32 = 0xff00_0000;
const MACH_HEADER_64_SIZE: usize = 32;
/// dyld maps at least the first page of every image; refuse larger commands.
const MAX_COMMAND_BYTES: usize = 1 << 20;

// The public dyld image API (<mach-o/dyld.h>).
unsafe extern "C" {
    fn _dyld_image_count() -> u32;
    fn _dyld_get_image_header(image_index: u32) -> *const u8;
    fn _dyld_get_image_name(image_index: u32) -> *const libc::c_char;
    fn _dyld_get_shared_cache_uuid(uuid: *mut u8) -> bool;
}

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
            return Err(unavailable("an image is not a regular file"));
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

#[derive(PartialEq, Eq)]
struct Image {
    path: PathBuf,
    stamp: Stamp,
    cputype: u32,
    cpusubtype: u32,
    /// The mapped header and load commands, compared with the file slice.
    commands: Vec<u8>,
}

#[derive(PartialEq, Eq)]
pub(super) struct Images {
    // Load order is observable through symbol resolution.
    images: Vec<Image>,
    /// Install names of shared-cache images, in load order.
    cached: Vec<Vec<u8>>,
    cache_uuid: Option<[u8; 16]>,
    loader_settings: BTreeMap<OsString, OsString>,
    /// Every image header address, in load order: dyld appends on load.
    epoch: Vec<usize>,
}

fn read_u32(bytes: &[u8], at: usize, big_endian: bool) -> io::Result<u32> {
    let word: [u8; 4] = bytes
        .get(at..at + 4)
        .and_then(|word| word.try_into().ok())
        .ok_or_else(|| unavailable("a header field is out of bounds"))?;
    Ok(if big_endian {
        u32::from_be_bytes(word)
    } else {
        u32::from_le_bytes(word)
    })
}

fn header_addresses() -> Vec<usize> {
    // SAFETY: dyld's image accessors take an index below the current count;
    // a concurrent unload yields null, which the comparison then reports.
    unsafe {
        (0.._dyld_image_count())
            .map(|index| _dyld_get_image_header(index) as usize)
            .collect()
    }
}

fn executable_path() -> io::Result<PathBuf> {
    let mut buffer = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: proc_pidpath writes at most the buffer length it is given.
    let length = unsafe {
        libc::proc_pidpath(
            libc::getpid(),
            buffer.as_mut_ptr().cast(),
            buffer.len() as u32,
        )
    };
    let length = usize::try_from(length).map_err(|_| unavailable("proc_pidpath failed"))?;
    if length == 0 {
        return Err(unavailable("proc_pidpath returned no path"));
    }
    buffer.truncate(length);
    Ok(PathBuf::from(OsString::from_vec(buffer)))
}

impl Images {
    pub(super) fn capture() -> io::Result<Self> {
        let loader_settings: BTreeMap<_, _> = std::env::vars_os()
            .filter(|(key, _)| key.as_bytes().starts_with(b"DYLD_"))
            .collect();
        let epoch = header_addresses();
        if epoch.is_empty() || epoch.contains(&0) {
            return Err(unavailable("dyld reported no images"));
        }
        let mut images = Vec::new();
        let mut cached = Vec::new();
        for (index, &address) in epoch.iter().enumerate() {
            // SAFETY: dyld keeps the header and its load commands mapped while
            // the image is loaded; the epoch check below rejects an unload.
            let header =
                unsafe { std::slice::from_raw_parts(address as *const u8, MACH_HEADER_64_SIZE) };
            if read_u32(header, 0, false)? != MH_MAGIC_64 {
                return Err(unavailable("a mapped header is not 64-bit Mach-O"));
            }
            let cputype = read_u32(header, 4, false)?;
            let cpusubtype = read_u32(header, 8, false)?;
            let commands_size = read_u32(header, 20, false)? as usize;
            let flags = read_u32(header, 24, false)?;
            // SAFETY: as above; the image index is below the observed count.
            let name = unsafe { _dyld_get_image_name(index as u32) };
            if name.is_null() {
                return Err(unavailable("dyld named no image path"));
            }
            // SAFETY: dyld returns a NUL-terminated path owned by the image.
            let name = unsafe { CStr::from_ptr(name) }.to_bytes().to_vec();
            if flags & MH_DYLIB_IN_CACHE != 0 {
                if index == 0 {
                    return Err(unavailable("the executable lies in the shared cache"));
                }
                cached.push(name);
                continue;
            }
            if commands_size > MAX_COMMAND_BYTES {
                return Err(unavailable("load commands exceed the bound"));
            }
            // SAFETY: as above.
            let commands = unsafe {
                std::slice::from_raw_parts(
                    address as *const u8,
                    MACH_HEADER_64_SIZE + commands_size,
                )
            }
            .to_vec();
            // The kernel names the main executable's vnode; dyld may hold the
            // spelling it was started with, which a later chdir reinterprets.
            let path = if index == 0 {
                executable_path()?
            } else {
                PathBuf::from(std::ffi::OsStr::from_bytes(&name))
            };
            if !path.is_absolute() {
                return Err(unavailable("an image path is relative"));
            }
            let stamp = Stamp::new(fs::metadata(&path)?)?;
            images.push(Image {
                path,
                stamp,
                cputype,
                cpusubtype,
                commands,
            });
        }
        let cache_uuid = if cached.is_empty() {
            None
        } else {
            let mut uuid = [0u8; 16];
            // SAFETY: the out parameter is a 16-byte uuid_t.
            if !unsafe { _dyld_get_shared_cache_uuid(uuid.as_mut_ptr()) } {
                return Err(unavailable("the shared cache has no UUID"));
            }
            Some(uuid)
        };
        if images.is_empty() || header_addresses() != epoch {
            return Err(unavailable("the loaded image list changed during capture"));
        }
        Ok(Self {
            images,
            cached,
            cache_uuid,
            loader_settings,
            epoch,
        })
    }

    pub(super) fn token(&self) -> [u8; 32] {
        let mut key = CompilationCacheKey::new(b"molt-host-image-observation-v1");
        for image in &self.images {
            image.stamp.record(&mut key);
        }
        self.record_cache(&mut key);
        for (name, value) in &self.loader_settings {
            key.field(b"loader-setting", name.as_bytes());
            key.field(b"value", value.as_bytes());
        }
        key.finish_bytes()
    }

    fn record_cache(&self, key: &mut CompilationCacheKey) {
        if let Some(uuid) = &self.cache_uuid {
            key.field(b"dyld-shared-cache", uuid);
        }
        for name in &self.cached {
            key.field(b"cached-image", name);
        }
    }

    pub(super) fn still_current(&self) -> bool {
        self.current().is_ok()
    }

    /// Why these images no longer describe the running process, if they do not.
    pub(super) fn current(&self) -> Result<(), &'static str> {
        if header_addresses() != self.epoch {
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
                return Err(unavailable("an image file changed before hashing"));
            }
            let offset = slice_offset(&file, image.cputype, image.cpusubtype)?;
            let mut commands = vec![0u8; image.commands.len()];
            file.read_exact_at(&mut commands, offset)?;
            if commands != image.commands {
                return Err(unavailable(
                    "an image file's load commands differ from the mapped ones",
                ));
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
                return Err(unavailable("an image file changed while hashing"));
            }
            key.field(b"mapped-image", &digest.finalize());
        }
        self.record_cache(&mut key);
        if !self.still_current() {
            return Err(unavailable("the loaded images changed while hashing"));
        }
        Ok(LoadedBackendProduct {
            identity: key.finish_bytes(),
            observation: self,
            revoked: Default::default(),
        })
    }
}

/// The file offset of the Mach-O slice dyld mapped for this architecture.
fn slice_offset(file: &File, cputype: u32, cpusubtype: u32) -> io::Result<u64> {
    let mut magic = [0u8; 8];
    file.read_exact_at(&mut magic, 0)?;
    let fat = match u32::from_be_bytes(magic[..4].try_into().unwrap()) {
        FAT_MAGIC => false,
        FAT_MAGIC_64 => true,
        _ => return Ok(0),
    };
    let count = u32::from_be_bytes(magic[4..].try_into().unwrap()) as usize;
    let entry = if fat { 32 } else { 20 };
    if count == 0 || count > 64 {
        return Err(unavailable("a universal header has an invalid slice count"));
    }
    let mut table = vec![0u8; count * entry];
    file.read_exact_at(&mut table, 8)?;
    let mut selected = None;
    for row in table.chunks_exact(entry) {
        let row_type = read_u32(row, 0, true)?;
        let row_subtype = read_u32(row, 4, true)?;
        if row_type != cputype || (row_subtype ^ cpusubtype) & !CPU_SUBTYPE_MASK != 0 {
            continue;
        }
        let offset = if fat {
            u64::from_be_bytes(row[8..16].try_into().unwrap())
        } else {
            u64::from(read_u32(row, 8, true)?)
        };
        if selected.replace(offset).is_some() {
            return Err(unavailable("a universal header repeats the architecture"));
        }
    }
    selected.ok_or_else(|| unavailable("no universal slice matches the mapped architecture"))
}

fn unavailable(reason: &'static str) -> io::Error {
    io::Error::other(format!(
        "dyld and the filesystem cannot identify the same host image: {reason}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use std::process::Command;

    /// The same image bytes at another installation are one product; one
    /// appended byte is another. dyld maps the appended copy unchanged, so the
    /// file digest, not the mapped header, carries the difference.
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
                .arg("backend_product::macos::tests::loaded_product_ignores_the_installation_and_binds_image_bytes")
                .env(CHILD, &output)
                .output()
                .unwrap();
            // A failed child names its status: a signal (such as a kill
            // during the operating system's first check of the copied
            // executable) leaves no output to explain it.
            assert!(
                child.status.success(),
                "probe child {} at {}: {}{}",
                child.status,
                path.display(),
                String::from_utf8_lossy(&child.stdout),
                String::from_utf8_lossy(&child.stderr)
            );
            let identity = fs::read(&output).unwrap();
            fs::remove_file(&output).unwrap();
            identity
        };
        // The kernel caches a validated code signature per file and kills
        // (SIGKILL) a later exec of a file changed in place, so the changed
        // image is its own copy, modified before its first exec.
        let changed = dir.join("changed");
        fs::copy(&exe, &changed).unwrap();
        File::options()
            .append(true)
            .open(&changed)
            .unwrap()
            .write_all(b"changed")
            .unwrap();
        let original = identity(&exe);
        assert_eq!(original, identity(&copy));
        assert_ne!(original, identity(&changed));
        fs::remove_dir_all(dir).unwrap();
    }

    /// The mapped header must match the file slice whose bytes are hashed.
    #[test]
    fn a_replaced_file_with_other_load_commands_is_refused() {
        let images = Images::capture().expect("running image custody");
        let main = &images.images[0];
        let dir = std::env::temp_dir().join(format!("molt-product-swap-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let other = dir.join("other");
        // A different Mach-O: one byte of the mapped commands changes.
        let mut bytes = fs::read(&main.path).unwrap();
        let offset = slice_offset(
            &File::open(&main.path).unwrap(),
            main.cputype,
            main.cpusubtype,
        )
        .unwrap() as usize;
        bytes[offset + MACH_HEADER_64_SIZE] ^= 0xff;
        fs::write(&other, &bytes).unwrap();
        let mut forged = Images {
            images: vec![Image {
                path: other.clone(),
                stamp: Stamp::new(fs::metadata(&other).unwrap()).unwrap(),
                cputype: main.cputype,
                cpusubtype: main.cpusubtype,
                commands: main.commands.clone(),
            }],
            cached: images.cached.clone(),
            cache_uuid: images.cache_uuid,
            loader_settings: images.loader_settings.clone(),
            epoch: images.epoch.clone(),
        };
        forged
            .images
            .extend(images.images.iter().skip(1).map(|image| Image {
                path: image.path.clone(),
                stamp: image.stamp,
                cputype: image.cputype,
                cpusubtype: image.cpusubtype,
                commands: image.commands.clone(),
            }));
        let refusal = forged
            .verify_content()
            .err()
            .expect("forged commands refused");
        assert!(
            refusal.to_string().contains("load commands differ"),
            "{refusal}"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    /// A revocation names what changed: the image list or an image file.
    #[test]
    fn current_names_what_changed() {
        let mut product = Images::capture()
            .and_then(Images::verify_content)
            .expect("running image custody");
        assert!(product.still_current());
        product.observation.epoch.push(usize::MAX);
        assert!(!product.still_current());
        product.observation.epoch.pop();
        assert_eq!(product.observation.current(), Ok(()));
        // A transient failure observed by a cache reader must also revoke
        // later compiler admissions, even after the snapshot matches again.
        assert_eq!(product.current(), Err("the loaded image list changed"));
        let images = &mut product.observation;
        let dir = std::env::temp_dir().join(format!("molt-product-now-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let copy = dir.join("backend");
        fs::copy(&images.images[0].path, &copy).unwrap();
        images.images[0].path = copy;
        assert_eq!(images.current(), Err("a loaded image file changed"));
        fs::remove_dir_all(dir).unwrap();
    }
}
