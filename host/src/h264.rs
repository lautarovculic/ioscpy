//! Safe wrapper over the VideoToolbox shim in `h264_decoder.m`. H.264 is
//! stateful so frames must be fed in order, which is why the network reader
//! thread drives this and not the window thread.

use crate::video::DecodedFrame;

/// Result of decoding one frame.
pub enum Decoded {
    /// A picture is ready.
    Frame(DecodedFrame),
    /// Nothing yet, still waiting for a keyframe or parameter sets.
    Pending,
    /// Couldn't decode. Caller should ask for a fresh keyframe.
    Failed,
}

#[cfg(target_os = "macos")]
mod ffi {
    use std::os::raw::c_int;

    #[repr(C)]
    pub struct Decoder {
        _private: [u8; 0],
    }

    extern "C" {
        pub fn ioscpy_h264_decoder_new() -> *mut Decoder;
        pub fn ioscpy_h264_decoder_free(dec: *mut Decoder);
        /// Decode and hand back the CVPixelBuffer itself (+1, caller releases).
        /// The pixels stay on the GPU; see metal_view.m for why that matters.
        pub fn ioscpy_h264_decoder_decode_surface(
            dec: *mut Decoder,
            avcc: *const u8,
            len: usize,
        ) -> *mut std::ffi::c_void;
        pub fn ioscpy_cf_release(reference: *mut std::ffi::c_void);
        /// Width (axis 0) or height (axis 1) of a decoded surface.
        pub fn ioscpy_pixel_buffer_size(pixel_buffer: *mut std::ffi::c_void, axis: i32) -> i32;
        /// Copy a surface into a BGRA buffer. Only the software fallback uses it.
        pub fn ioscpy_pixel_buffer_copy_bgra(
            pixel_buffer: *mut std::ffi::c_void,
            dst: *mut u8,
            dst_len: usize,
            out_w: *mut i32,
            out_h: *mut i32,
        ) -> i32;
        pub fn ioscpy_h264_decoder_decode(
            dec: *mut Decoder,
            avcc: *const u8,
            len: usize,
            out_bgra: *mut *const u8,
            out_w: *mut c_int,
            out_h: *mut c_int,
        ) -> c_int;
    }
}

/// A decoded picture that lives on the GPU, released on drop.
#[cfg(target_os = "macos")]
pub struct PixelSurface {
    raw: *mut std::ffi::c_void,
    /// Present only for the MJPEG fallback, which has no GPU buffer of its own.
    /// Kept alive so `as_pixels` can hand out the pixels the renderer uploads.
    owned_pixels: Option<Vec<u32>>,
    width: usize,
    height: usize,
}

#[cfg(target_os = "macos")]
impl PixelSurface {
    /// Give up ownership of the reference.
    ///
    /// For handing the surface to something that keeps it past this value's
    /// lifetime (the renderer holds a frame until the GPU has drawn it). Without
    /// this the Drop below would release a buffer the caller now owns, and the
    /// result is a double free inside CoreVideo.
    pub fn into_raw(mut self) -> *mut std::ffi::c_void {
        let raw = self.raw;
        self.raw = std::ptr::null_mut();
        std::mem::forget(self);
        raw
    }

    /// A CPU-side picture with no GPU surface behind it (the MJPEG path).
    pub fn from_pixels(pixels: Vec<u32>, width: usize, height: usize) -> Self {
        PixelSurface {
            raw: std::ptr::null_mut(),
            owned_pixels: Some(pixels),
            width,
            height,
        }
    }

    /// Copy this picture into CPU pixels.
    ///
    /// The expensive path, kept for the software fallback: it pulls the pixels out
    /// of the decoder's surface so a window without Metal still has something to
    /// draw.
    pub fn to_pixels(&self) -> Option<(Vec<u32>, usize, usize)> {
        if let Some(px) = &self.owned_pixels {
            return Some((px.clone(), self.width, self.height));
        }
        if self.raw.is_null() {
            return None;
        }
        let (w, h) = (self.width, self.height);
        let mut buf = vec![0u8; w * h * 4];
        let mut out_w = 0;
        let mut out_h = 0;
        let rc = unsafe {
            ffi::ioscpy_pixel_buffer_copy_bgra(
                self.raw,
                buf.as_mut_ptr(),
                buf.len(),
                &mut out_w,
                &mut out_h,
            )
        };
        if rc != 1 {
            return None;
        }
        // BGRA in memory, which on little-endian reads as 0xAARRGGBB: the layout
        // minifb's buffer wants, so no per-pixel work is needed.
        let px: Vec<u32> = buf
            .chunks_exact(4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        Some((px, out_w as usize, out_h as usize))
    }
}

#[cfg(target_os = "macos")]
// The raw pointer is a CoreVideo object, which is reference counted and safe to
// move between threads; only the *wrapper* has no automatic guarantee. The renderer
// is the only consumer and it runs on the main thread, so moving the handle there
// through the frame slot is the whole of the usage.
#[cfg(target_os = "macos")]
unsafe impl Send for PixelSurface {}

#[cfg(target_os = "macos")]
impl Drop for PixelSurface {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { ffi::ioscpy_cf_release(self.raw) };
        }
    }
}

#[cfg(target_os = "macos")]
pub struct H264Decoder {
    inner: *mut ffi::Decoder,
}

#[cfg(target_os = "macos")]
impl H264Decoder {
    /// Make a decoder, or `None` if VideoToolbox setup failed.
    pub fn new() -> Option<Self> {
        let inner = unsafe { ffi::ioscpy_h264_decoder_new() };
        if inner.is_null() {
            None
        } else {
            Some(Self { inner })
        }
    }

    /// Decode one frame and return its CVPixelBuffer, without copying the pixels.
    ///
    /// `None` means "no picture this time" or a failure; the caller treats both the
    /// same way it treats `Decoded::Pending` and `Decoded::Failed`, since either
    /// only leads to waiting for the next frame or asking for a keyframe.
    ///
    /// The returned buffer owns a +1 reference that the caller must release. It is
    /// wrapped in a small guard so a dropped frame cannot leak a decode surface,
    /// which at 60 fps would be a fast way to exhaust memory.
    pub fn decode_surface(&mut self, avcc: &[u8]) -> Option<PixelSurface> {
        let rc = unsafe {
            ffi::ioscpy_h264_decoder_decode_surface(self.inner, avcc.as_ptr(), avcc.len())
        };
        if rc.is_null() {
            None
        } else {
            Some(PixelSurface {
                raw: rc,
                owned_pixels: None,
                width: unsafe { ffi::ioscpy_pixel_buffer_size(rc, 0) } as usize,
                height: unsafe { ffi::ioscpy_pixel_buffer_size(rc, 1) } as usize,
            })
        }
    }

    /// Decode one AVCC frame (4-byte length-prefixed NALs, may carry SPS/PPS).
    pub fn decode(&mut self, avcc: &[u8]) -> Decoded {
        let mut out_ptr: *const u8 = std::ptr::null();
        let mut w: i32 = 0;
        let mut h: i32 = 0;
        let rc = unsafe {
            ffi::ioscpy_h264_decoder_decode(
                self.inner,
                avcc.as_ptr(),
                avcc.len(),
                &mut out_ptr,
                &mut w,
                &mut h,
            )
        };
        match rc {
            1 if !out_ptr.is_null() && w > 0 && h > 0 => {
                let width = w as usize;
                let height = h as usize;
                // the shim owns this buffer until the next decode, so copy it
                // into a frame we own before returning
                let bgra = unsafe { std::slice::from_raw_parts(out_ptr, width * height * 4) };
                let mut buf = vec![0u32; width * height];
                for (i, px) in buf.iter_mut().enumerate() {
                    let b = bgra[i * 4] as u32;
                    let g = bgra[i * 4 + 1] as u32;
                    let r = bgra[i * 4 + 2] as u32;
                    *px = (r << 16) | (g << 8) | b;
                }
                Decoded::Frame(DecodedFrame { buf, width, height })
            }
            0 => Decoded::Pending,
            _ => Decoded::Failed,
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for H264Decoder {
    fn drop(&mut self) {
        unsafe { ffi::ioscpy_h264_decoder_free(self.inner) };
    }
}

#[cfg(not(target_os = "macos"))]
use openh264::{decoder::Decoder, formats::YUVSource};
#[cfg(not(target_os = "macos"))]
use yuvutils_rs::{yuv420_to_bgra, YuvPlanarImage, YuvRange, YuvStandardMatrix};

#[cfg(not(target_os = "macos"))]
pub struct H264Decoder {
    inner: Decoder,
    // Reused between frames so the Annex-B conversion is a copy, not an
    // allocation.
    annex_b: Vec<u8>,
}

#[cfg(not(target_os = "macos"))]
const H264_ANNEX_B_START: [u8; 4] = [0, 0, 0, 1];

/// Convert one AVCC sample (4-byte big-endian length, then NAL, repeated) into
/// the Annex-B form openh264 expects (start code, then NAL, repeated). Returns
/// `false` if the lengths don't add up, which means a malformed frame.
#[cfg(not(target_os = "macos"))]
fn avcc_to_annex_b(avcc: &[u8], out: &mut Vec<u8>) -> bool {
    out.clear();
    let mut i = 0;
    while i + 4 <= avcc.len() {
        let nal_len = u32::from_be_bytes([avcc[i], avcc[i + 1], avcc[i + 2], avcc[i + 3]]) as usize;
        i += 4;
        if nal_len == 0 || i + nal_len > avcc.len() {
            return false;
        }
        out.extend_from_slice(&H264_ANNEX_B_START);
        out.extend_from_slice(&avcc[i..i + nal_len]);
        i += nal_len;
    }
    i == avcc.len()
}

#[cfg(not(target_os = "macos"))]
impl H264Decoder {
    pub fn new() -> Option<Self> {
        Decoder::new().ok().map(|inner| Self {
            inner,
            annex_b: Vec::new(),
        })
    }

    pub fn decode(&mut self, avcc: &[u8]) -> Decoded {
        if !avcc_to_annex_b(avcc, &mut self.annex_b) {
            return Decoded::Failed;
        }
        match self.inner.decode(&self.annex_b) {
            Ok(Some(yuv)) => {
                let (width, height) = yuv.dimensions();
                let (sy, su, sv) = yuv.strides();
                let src = YuvPlanarImage {
                    y_plane: yuv.y(),
                    y_stride: sy as u32,
                    u_plane: yuv.u(),
                    u_stride: su as u32,
                    v_plane: yuv.v(),
                    v_stride: sv as u32,
                    width: width as u32,
                    height: height as u32,
                };

                // One SIMD pass writes BGRA straight into the window's u32
                // frame. openh264's own write_rgb8 (0.9.x) falls back to scalar
                // when width % 8 != 0, which is the case for every 738x1600
                // device frame.
                let mut buf = vec![0u32; width * height];
                let dst: &mut [u8] = bytemuck::cast_slice_mut(&mut buf);
                match yuv420_to_bgra(
                    &src,
                    dst,
                    (width * 4) as u32,
                    YuvRange::Limited,
                    YuvStandardMatrix::Bt601,
                ) {
                    Ok(()) => {
                        // Keep the frame contract 0x00RRGGBB. minifb ignores the
                        // high byte on every backend we use, but masking keeps
                        // the buffer identical to the JPEG path.
                        for px in &mut buf {
                            *px &= 0x00FF_FFFF;
                        }
                        Decoded::Frame(DecodedFrame { buf, width, height })
                    }
                    Err(e) => {
                        crate::warn!("h264 color conversion failed: {e}");
                        Decoded::Failed
                    }
                }
            }
            Ok(None) => Decoded::Pending,
            Err(e) => {
                crate::warn!("h264 decode error: {e}");
                Decoded::Failed
            }
        }
    }
}
