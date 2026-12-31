//! The clipboard of macOS.

use crate::{Board, Clip, Kind, MOST, choose, is_picture};
use objc2::available;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2_app_kit::*;
use objc2_core_graphics::{CGColorSpace, kCGColorSpaceSRGB};
use objc2_core_image::{
    CIContext, CIImage, kCIFormatRGBA8, kCIImageApplyOrientationProperty, kCIImageToneMapHDRtoSDR,
};
use objc2_foundation::{NSArray, NSData, NSDictionary, NSNumber, NSString, NSURL};
use std::path::{Path, PathBuf};

/// Password managers mark what nobody should keep: <https://nspasteboard.org>.
const PRIVATE: [&str; 2] = ["org.nspasteboard.ConcealedType", "org.nspasteboard.TransientType"];

pub struct MacBoard;

fn name(k: Kind) -> &'static NSPasteboardType {
    // SAFETY: constants of AppKit.
    unsafe {
        match k {
            Kind::Text => NSPasteboardTypeString,
            Kind::Html => NSPasteboardTypeHTML,
            Kind::Rtf => NSPasteboardTypeRTF,
            Kind::Png => NSPasteboardTypePNG,
        }
    }
}

/// Whether the user forbade this program to read the clipboard by itself.
pub fn forbidden() -> bool {
    available!(macos = 15.4)
        && NSPasteboard::generalPasteboard().accessBehavior() == NSPasteboardAccessBehavior::AlwaysDeny
}

/// What the clipboard gave, before the slow part.
pub struct Raw {
    /// The names of everything in it, without the content.
    pub types: Vec<String>,
    parts: Vec<(Kind, Vec<u8>)>,
    /// In a format that the other side may not know.
    picture: Option<Vec<u8>>,
    file: Option<PathBuf>,
}

impl Raw {
    pub fn take() -> Option<Self> {
        autoreleasepool(|_| {
            let b = NSPasteboard::generalPasteboard();
            let types: Vec<String> = b.types()?.iter().map(|t| t.to_string()).collect();
            if PRIVATE.iter().any(|p| types.iter().any(|t| t == p)) {
                return None;
            }
            let choice = choose(&types);
            let data = |t: &NSPasteboardType| b.dataForType(t).map(|d| d.to_vec());
            let parts = choice.kinds.iter().filter_map(|k| Some((*k, data(name(*k))?))).collect();
            let picture = choice.picture.and_then(|t| data(&NSString::from_str(t)));
            let one = b.pasteboardItems().is_some_and(|all| all.count() == 1);
            let file = if choice.file && one { file(&b) } else { None };
            Some(Self { types, parts, picture, file })
        })
    }

    /// Everything as the other side can use it.
    pub fn clip(mut self) -> Option<Clip> {
        // Whoever copies the file of a picture means the picture, not its name.
        let whole = self.file.as_deref().and_then(read).and_then(png);
        if let Some(p) = whole.filter(|p| p.len() <= MOST) {
            return Clip::new(vec![(Kind::Png, p)]);
        }
        self.parts.extend(self.picture.and_then(png).map(|p| (Kind::Png, p)));
        Clip::new(self.parts)
    }
}

/// Where the copied file is, if it is a picture.
fn file(b: &NSPasteboard) -> Option<PathBuf> {
    // SAFETY: a constant of AppKit.
    let url = b.stringForType(unsafe { NSPasteboardTypeFileURL })?;
    // The Finder may give a number instead of a path.
    let path = PathBuf::from(NSURL::URLWithString(&url)?.filePathURL()?.path()?.to_string());
    is_picture(&path).then_some(path)
}

/// macOS may ask the user first, or not allow it.
fn read(p: &Path) -> Option<Vec<u8>> {
    let small = std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() <= 4 * MOST as u64);
    small.then(|| std::fs::read(p).ok()).flatten()
}

/// Copies come in many formats: old programs only give TIFF, and a screenshot in
/// HDR is only there as HEIC. Every system and program knows PNG.
fn png(from: Vec<u8>) -> Option<Vec<u8>> {
    if Kind::Png.fits(&from) {
        return Some(from);
    }
    autoreleasepool(|_| {
        let data = NSData::with_bytes(&from);
        drop(from);
        let yes: Retained<AnyObject> = NSNumber::new_bool(true).into();
        // SAFETY: constants of the frameworks, and both options take a boolean.
        // The empty dictionary is a valid set of options.
        let drawn = unsafe {
            let options = NSDictionary::from_retained_objects(
                &[kCIImageToneMapHDRtoSDR, kCIImageApplyOrientationProperty],
                &[yes.clone(), yes],
            );
            CIImage::imageWithData_options(&data, Some(&options)).and_then(|image| {
                CIContext::context().PNGRepresentationOfImage_format_colorSpace_options(
                    &image,
                    kCIFormatRGBA8,
                    &*CGColorSpace::with_name(Some(kCGColorSpaceSRGB))?,
                    &NSDictionary::new(),
                )
            })
        };
        // For what the first one does not know.
        let drawn = drawn.or_else(|| {
            let image = NSBitmapImageRep::imageRepWithData(&data)?;
            // SAFETY: an empty dictionary is a valid set of properties.
            unsafe { image.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) }
        });
        drawn.map(|d| d.to_vec())
    })
}

impl Board for MacBoard {
    fn count(&self) -> i64 {
        autoreleasepool(|_| NSPasteboard::generalPasteboard().changeCount() as i64)
    }

    fn read(&self) -> Option<Clip> {
        Raw::take()?.clip()
    }

    fn write(&self, clip: &Clip) -> i64 {
        autoreleasepool(|_| {
            let item = NSPasteboardItem::new();
            for (k, d) in clip.parts() {
                item.setData_forType(&NSData::with_bytes(d), name(k));
            }
            let b = NSPasteboard::generalPasteboard();
            b.clearContents();
            let item: Retained<ProtocolObject<dyn NSPasteboardWriting>> = ProtocolObject::from_retained(item);
            b.writeObjects(&NSArray::from_retained_slice(&[item]));
            b.changeCount() as i64
        })
    }
}
