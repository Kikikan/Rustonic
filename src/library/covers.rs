//! Cover images: the original from its file, or a smaller copy kept in the disk cache.

use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Cursor, Read};
use std::path::{Path, PathBuf};

use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{ImageReader, Limits};
use lofty::file::TaggedFileExt;
use sha2::{Digest, Sha256};

use super::tags::image_type;
use crate::access::{Access, explain};
use crate::cache;

/// The largest size an app can ask for. Larger requests get this size.
pub const MAX_SIZE: u32 = 1200;
/// Larger image files are not served at all, so a huge file cannot fill the memory.
pub const MAX_FILE_SIZE: u64 = 32 * 1024 * 1024;
/// Images wider or taller than this are not decoded. Their original is served instead.
const MAX_DIMENSION: u32 = 10_000;
/// The most memory one decoding may use: enough for a 4,600 × 4,600 colour image.
const MAX_DECODE_MEMORY: u64 = 64 * 1024 * 1024;
const JPEG_QUALITY: u8 = 85;

/// Where an image is, as the database has it.
pub struct Source {
    /// The audio file it is embedded in, or the image file.
    pub path: PathBuf,
    pub embedded: bool,
    pub hash: Vec<u8>,
}

/// Where smaller copies are kept.
pub struct Copies {
    pub folder: PathBuf,
    /// In bytes, for everything in the folder.
    pub limit: Option<u64>,
}

/// An image to send.
pub struct Cover {
    pub data: Vec<u8>,
    pub mime_type: &'static str,
}

#[derive(Debug)]
pub enum CoverError {
    /// The file is gone, unreadable or not an image any more.
    Unavailable(String),
    TooLarge,
}

/// Returns the image, at most `size` pixels wide and high if a size is given. Smaller copies are
/// kept in the cache.
pub fn load(source: &Source, size: Option<u32>, copies: &Copies) -> Result<Cover, CoverError> {
    let Some(size) = size.map(|size| size.clamp(1, MAX_SIZE)) else {
        return original(source);
    };
    let cached = cache_path(&copies.folder, &source.hash, size);
    if let Ok(data) = fs::read(&cached) {
        return Ok(Cover {
            data,
            mime_type: "image/jpeg",
        });
    }
    let original = original(source)?;
    match resize(&original.data, size) {
        Some(data) => {
            store(&cached, &data);
            if let Some(limit) = copies.limit {
                cache::shrink(&copies.folder, limit);
            }
            Ok(Cover {
                data,
                mime_type: "image/jpeg",
            })
        }
        // Already small enough, or too large to decode safely.
        None => Ok(original),
    }
}

/// The original image, checked against its type and size.
fn original(source: &Source) -> Result<Cover, CoverError> {
    let data = if source.embedded {
        embedded(&source.path, &source.hash)?
    } else {
        read_limited(&source.path)?
    };
    let mime_type = image_type(&data)
        .ok_or_else(|| CoverError::Unavailable("the file is no longer an image".to_owned()))?;
    Ok(Cover { data, mime_type })
}

fn unavailable(path: &Path, error: &io::Error) -> CoverError {
    let problem = explain(error, path, Access::Read);
    CoverError::Unavailable(format!("{}: {problem}", path.display()))
}

fn read_limited(path: &Path) -> Result<Vec<u8>, CoverError> {
    let file = File::open(path).map_err(|error| unavailable(path, &error))?;
    let mut data = Vec::new();
    file.take(MAX_FILE_SIZE + 1)
        .read_to_end(&mut data)
        .map_err(|error| unavailable(path, &error))?;
    if data.len() as u64 > MAX_FILE_SIZE {
        return Err(CoverError::TooLarge);
    }
    Ok(data)
}

/// The embedded picture with this hash, from the audio file's tags.
fn embedded(path: &Path, hash: &[u8]) -> Result<Vec<u8>, CoverError> {
    File::open(path).map_err(|error| unavailable(path, &error))?;
    let file = lofty::read_from_path(path)
        .map_err(|error| CoverError::Unavailable(format!("{}: {error}", path.display())))?;
    file.tags()
        .iter()
        .flat_map(|tag| tag.pictures())
        .find(|picture| Sha256::digest(picture.data()).as_slice() == hash)
        .map(|picture| picture.data().to_vec())
        .ok_or_else(|| CoverError::Unavailable(format!("{}: the picture is gone", path.display())))
}

/// A JPEG copy that fits in `size` × `size`, or `None` if the image is small enough already
/// or cannot be decoded within the limits.
fn resize(data: &[u8], size: u32) -> Option<Vec<u8>> {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_MEMORY);
    let mut reader = ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .ok()?;
    reader.limits(limits);
    let image = match reader.decode() {
        Ok(image) => image,
        Err(error) => {
            tracing::warn!("cannot decode a cover image: {error}");
            return None;
        }
    };
    if image.width() <= size && image.height() <= size {
        return None;
    }
    let smaller = image.resize(size, size, FilterType::Lanczos3).into_rgb8();
    let mut output = Vec::new();
    JpegEncoder::new_with_quality(&mut output, JPEG_QUALITY)
        .encode_image(&smaller)
        .ok()?;
    Some(output)
}

fn cache_path(folder: &Path, hash: &[u8], size: u32) -> PathBuf {
    let mut name = String::new();
    for byte in hash {
        let _ = write!(name, "{byte:02x}");
    }
    folder.join(format!("{name}-{size}.jpg"))
}

/// Writes the copy next to its final place first, so that a reader never sees half a file.
/// A failure only costs the cache.
fn store(path: &Path, data: &[u8]) {
    let temporary = path.with_extension("part");
    let written = path
        .parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|()| fs::write(&temporary, data))
        .and_then(|()| fs::rename(&temporary, path));
    if let Err(error) = written {
        let folder = path.parent().unwrap_or(path);
        tracing::warn!(
            "cannot store a cover in the cache: {}",
            explain(&error, folder, Access::Write)
        );
        let _ = fs::remove_file(&temporary);
    }
}

#[cfg(test)]
mod tests {
    use image::{ImageFormat, RgbImage};

    use super::*;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut data = Vec::new();
        RgbImage::from_pixel(width, height, image::Rgb([200, 30, 30]))
            .write_to(&mut Cursor::new(&mut data), ImageFormat::Png)
            .unwrap();
        data
    }

    fn dimensions(data: &[u8]) -> (u32, u32) {
        ImageReader::new(Cursor::new(data))
            .with_guessed_format()
            .unwrap()
            .into_dimensions()
            .unwrap()
    }

    fn copies(dir: &Path) -> Copies {
        Copies {
            folder: dir.to_owned(),
            limit: None,
        }
    }

    fn source(dir: &Path, data: &[u8]) -> Source {
        let path = dir.join("cover.png");
        fs::write(&path, data).unwrap();
        Source {
            path,
            embedded: false,
            hash: Sha256::digest(data).to_vec(),
        }
    }

    #[test]
    fn covers_are_resized_cached_and_never_enlarged() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let original = png(400, 200);
        let source = source(dir.path(), &original);

        let full = load(&source, None, &copies(&cache)).unwrap();
        assert_eq!(
            (full.data.as_slice(), full.mime_type),
            (original.as_slice(), "image/png")
        );

        let small = load(&source, Some(100), &copies(&cache)).unwrap();
        assert_eq!(small.mime_type, "image/jpeg");
        assert_eq!(dimensions(&small.data), (100, 50));
        assert_eq!(fs::read_dir(&cache).unwrap().count(), 1);
        // The second time it comes from the cache, even if the original is gone.
        fs::remove_file(&source.path).unwrap();
        assert_eq!(
            load(&source, Some(100), &copies(&cache)).unwrap().data,
            small.data
        );

        let source = self::source(dir.path(), &original);
        let same = load(&source, Some(1000), &copies(&cache)).unwrap();
        assert_eq!(same.data, original);
        let capped = load(
            &self::source(dir.path(), &png(3000, 1500)),
            Some(5000),
            &copies(&cache),
        )
        .unwrap();
        assert_eq!(dimensions(&capped.data), (MAX_SIZE, MAX_SIZE / 2));
    }

    #[test]
    fn huge_images_are_not_decoded() {
        assert_eq!(resize(&png(MAX_DIMENSION + 1, 1), 100), None);
        assert_eq!(resize(&png(1, MAX_DIMENSION + 1), 100), None);
        assert!(resize(&png(MAX_DIMENSION, 1), 100).is_some());

        let dir = tempfile::tempdir().unwrap();
        let big = dir.path().join("big.png");
        let file = File::create(&big).unwrap();
        file.set_len(MAX_FILE_SIZE + 1).unwrap();
        let source = Source {
            path: big,
            embedded: false,
            hash: vec![0; 32],
        };
        assert!(matches!(
            load(&source, Some(100), &copies(dir.path())),
            Err(CoverError::TooLarge)
        ));
        assert!(matches!(
            load(&source, None, &copies(dir.path())),
            Err(CoverError::TooLarge)
        ));
    }

    #[test]
    fn missing_and_changed_files_are_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let source = Source {
            path: dir.path().join("gone.png"),
            embedded: false,
            hash: vec![0; 32],
        };
        assert!(matches!(
            load(&source, None, &copies(dir.path())),
            Err(CoverError::Unavailable(_))
        ));
        let text = self::source(dir.path(), b"not an image");
        assert!(matches!(
            load(&text, None, &copies(dir.path())),
            Err(CoverError::Unavailable(_))
        ));
    }
}
