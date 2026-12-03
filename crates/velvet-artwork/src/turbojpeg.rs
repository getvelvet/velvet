//! Optional system libjpeg-turbo 3 acceleration on GNU/Linux. No build-time
//! dependency: the Rust codec remains available without the shared library.

use std::ffi::{c_char, c_int, c_void};
use std::sync::OnceLock;

use image::RgbImage;

type Handle = *mut c_void;
type Init = unsafe extern "C" fn(c_int) -> Handle;
type Destroy = unsafe extern "C" fn(Handle);
type Set = unsafe extern "C" fn(Handle, c_int, c_int) -> c_int;
type Size = unsafe extern "C" fn(c_int, c_int, c_int) -> usize;
type Get = unsafe extern "C" fn(Handle, c_int) -> c_int;
type Header = unsafe extern "C" fn(Handle, *const u8, usize) -> c_int;
type Scale = unsafe extern "C" fn(Handle, ScalingFactor) -> c_int;
type Decompress = unsafe extern "C" fn(Handle, *const u8, usize, *mut u8, c_int, c_int) -> c_int;
type Planes = unsafe extern "C" fn(Handle, *const u8, usize, *mut *mut u8, *mut c_int) -> c_int;

#[repr(C)]
struct ScalingFactor {
    num: c_int,
    denom: c_int,
}
type Compress = unsafe extern "C" fn(
    Handle,
    *const u8,
    c_int,
    c_int,
    c_int,
    c_int,
    *mut *mut u8,
    *mut usize,
) -> c_int;

#[link(name = "dl")]
unsafe extern "C" {
    fn dlopen(name: *const c_char, flags: c_int) -> Handle;
    fn dlsym(library: Handle, name: *const c_char) -> *mut c_void;
    fn dlclose(library: Handle) -> c_int;
    fn memchr(bytes: *const u8, ch: c_int, len: usize) -> *const u8;
}

pub(crate) fn find_marker(bytes: &[u8]) -> Option<usize> {
    // SAFETY: the slice holds `len` live bytes; memchr returns null or a
    // pointer into that same range.
    let ptr = unsafe { memchr(bytes.as_ptr(), 0xff, bytes.len()) };
    if ptr.is_null() {
        None
    } else {
        Some(unsafe { ptr.offset_from(bytes.as_ptr()) } as usize)
    }
}

struct Api {
    init: Init,
    destroy: Destroy,
    set: Set,
    worst_case: Size,
    compress: Compress,
    get: Get,
    header: Header,
    scale: Scale,
    decompress: Decompress,
    planes: Planes,
}

impl Api {
    fn get() -> Option<&'static Self> {
        static API: OnceLock<Option<Api>> = OnceLock::new();
        API.get_or_init(Self::load).as_ref()
    }

    fn load() -> Option<Self> {
        // SAFETY: the paths and symbol names are NUL-terminated. Each symbol
        // is converted to its exact signature from the TurboJPEG 3 API. On
        // success the loader reference stays alive as long as the process.
        unsafe {
            let lib = dlopen(c"libturbojpeg.so.0".as_ptr(), 2); // RTLD_NOW | RTLD_LOCAL
            if lib.is_null() {
                return None;
            }
            macro_rules! load {
                ($name:literal, $ty:ty) => {{
                    let ptr = dlsym(lib, $name.as_ptr());
                    if ptr.is_null() {
                        dlclose(lib);
                        return None;
                    }
                    std::mem::transmute::<*mut c_void, $ty>(ptr)
                }};
            }
            Some(Self {
                init: load!(c"tj3Init", Init),
                destroy: load!(c"tj3Destroy", Destroy),
                set: load!(c"tj3Set", Set),
                worst_case: load!(c"tj3JPEGBufSize", Size),
                compress: load!(c"tj3Compress8", Compress),
                get: load!(c"tj3Get", Get),
                header: load!(c"tj3DecompressHeader", Header),
                scale: load!(c"tj3SetScalingFactor", Scale),
                decompress: load!(c"tj3Decompress8", Decompress),
                planes: load!(c"tj3DecompressToYUVPlanes8", Planes),
            })
        }
    }
}

struct Codec<'a> {
    api: &'a Api,
    handle: Handle,
}

impl Codec<'_> {
    fn new(api: &Api, mode: c_int) -> Option<Codec<'_>> {
        // SAFETY: api always points to an open TurboJPEG 3 library.
        let handle = unsafe { (api.init)(mode) };
        (!handle.is_null()).then_some(Codec { api, handle })
    }

    fn set(&self, key: c_int, value: c_int) -> Option<()> {
        // SAFETY: handle was created by this API and is not shared.
        (unsafe { (self.api.set)(self.handle, key, value) } == 0).then_some(())
    }
}

impl Drop for Codec<'_> {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: the codec owns the handle.
            unsafe { (self.api.destroy)(self.handle) };
        }
    }
}

pub(crate) fn encode420(img: &RgbImage, quality: u8) -> Option<Vec<u8>> {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 || w > crate::MAX_ARTWORK_DIMENSION || h > crate::MAX_ARTWORK_DIMENSION {
        return None;
    }
    let (w, h) = (w as c_int, h as c_int);
    let api = Api::get()?;
    let codec = Codec::new(api, 0)?; // TJINIT_COMPRESS
    codec.set(2, 1)?; // TJPARAM_NOREALLOC
    codec.set(3, i32::from(quality.clamp(1, 100)))?; // TJPARAM_QUALITY
    codec.set(4, 2)?; // TJPARAM_SUBSAMP = TJSAMP_420
    // SAFETY: the dimensions and sampling are supported by this API.
    let mut size = unsafe { (api.worst_case)(w, h, 2) };
    if size == 0 || size as u64 > crate::MAX_ARTWORK_ALLOC {
        return None;
    }
    let mut out = Vec::with_capacity(size);
    let mut ptr = out.as_mut_ptr();
    // SAFETY: the validated source has w*h RGB pixels. A caller-owned buffer
    // of the documented worst-case size is provided with NOREALLOC set.
    unsafe {
        if (api.compress)(
            codec.handle,
            img.as_raw().as_ptr(),
            w,
            w * 3,
            h,
            0,
            &mut ptr,
            &mut size,
        ) != 0
            || ptr != out.as_mut_ptr()
            || size > out.capacity()
        {
            return None;
        }
        out.set_len(size);
    }
    Some(out)
}

fn open_decoder(bytes: &[u8], size: (u32, u32), output_len: usize) -> Option<Codec<'static>> {
    let (w, h) = size;
    if w == 0 || h == 0 || w > crate::MAX_ARTWORK_DIMENSION || h > crate::MAX_ARTWORK_DIMENSION {
        return None;
    }
    let api = Api::get()?;
    let codec = Codec::new(api, 1)?; // TJINIT_DECOMPRESS
    let budget = crate::MAX_ARTWORK_ALLOC.checked_sub(output_len as u64)? / 1_000_000;
    if budget == 0 {
        return None;
    }
    codec.set(0, 1)?; // TJPARAM_STOPONWARNING
    codec.set(13, 32)?; // TJPARAM_SCANLIMIT
    codec.set(23, budget as c_int)?; // TJPARAM_MAXMEMORY
    // SAFETY: the handle is private, and the compressed byte slice is live.
    unsafe {
        if (api.header)(codec.handle, bytes.as_ptr(), bytes.len()) != 0
            || (api.get)(codec.handle, 5) != w as c_int // TJPARAM_JPEGWIDTH
            || (api.get)(codec.handle, 6) != h as c_int // TJPARAM_JPEGHEIGHT
            || (api.get)(codec.handle, 7) != 8 // TJPARAM_PRECISION
            || (api.get)(codec.handle, 8) != 1
        // TJPARAM_COLORSPACE = TJCS_YCbCr
        {
            return None;
        }
    }
    Some(codec)
}

pub(crate) fn decode_rgb(bytes: &[u8], size: (u32, u32), reduction: u32) -> Option<Vec<u8>> {
    let (w, h) = size;
    if w == 0
        || h == 0
        || w > crate::MAX_ARTWORK_DIMENSION
        || h > crate::MAX_ARTWORK_DIMENSION
        || !w.is_multiple_of(reduction)
        || !h.is_multiple_of(reduction)
    {
        return None;
    }
    let stride = w / reduction * 3;
    let len = (stride * (h / reduction)) as usize;
    let codec = open_decoder(bytes, size, len)?;
    let api = codec.api;
    // SAFETY: the handle is private, and bytes remains live throughout decode.
    unsafe {
        if (api.scale)(
            codec.handle,
            ScalingFactor {
                num: 1,
                denom: reduction as c_int,
            },
        ) != 0
        {
            return None;
        }
        // JPEG dimensions and scaling were both verified above. At TJPF_RGB
        // the decoder writes every byte of `h / reduction` packed RGB rows.
        let mut out = Vec::<u8>::with_capacity(len);
        if (api.decompress)(
            codec.handle,
            bytes.as_ptr(),
            bytes.len(),
            out.as_mut_ptr(),
            stride as c_int,
            0,
        ) != 0
        {
            return None;
        }
        out.set_len(len);
        Some(out)
    }
}

pub(crate) struct Ycbcr {
    pub data: [Vec<u8>; 3],
    pub stride: [usize; 3],
    pub height: [usize; 3],
}

pub(crate) fn decode_planes(
    bytes: &[u8],
    size: (u32, u32),
    (sx, sy): (usize, usize),
) -> Option<Ycbcr> {
    let (w, h) = (size.0 as usize, size.1 as usize);
    if w > crate::MAX_ARTWORK_DIMENSION as usize || h > crate::MAX_ARTWORK_DIMENSION as usize {
        return None;
    }
    let subsamp = match (sx, sy) {
        (1, 1) => 0,
        (2, 1) => 1,
        (2, 2) => 2,
        (1, 2) => 4,
        _ => return None,
    };
    let stride = [w.next_multiple_of(sx), w.div_ceil(sx), w.div_ceil(sx)];
    let height = [h.next_multiple_of(sy), h.div_ceil(sy), h.div_ceil(sy)];
    let sizes = [0, 1, 2].map(|i| stride[i] * height[i]);
    let codec = open_decoder(bytes, size, sizes.iter().sum())?;
    let api = codec.api;
    let mut data = sizes.map(Vec::<u8>::with_capacity);
    let mut ptrs = data.each_mut().map(Vec::as_mut_ptr);
    let mut strides = stride.map(|s| s as c_int);
    // SAFETY: verify the chroma layout against the header. Each destination
    // holds the entire plane at its documented padded dimensions.
    unsafe {
        if (api.get)(codec.handle, 4) != subsamp
            || (api.planes)(
                codec.handle,
                bytes.as_ptr(),
                bytes.len(),
                ptrs.as_mut_ptr(),
                strides.as_mut_ptr(),
            ) != 0
        {
            return None;
        }
        for (plane, len) in data.iter_mut().zip(sizes) {
            plane.set_len(len);
        }
    }
    Some(Ycbcr {
        data,
        stride,
        height,
    })
}
