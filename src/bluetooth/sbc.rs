//! Minimal FFI wrapper around libsbc: the decoder for phones, and an encoder for the fake
//! phone of the whole-program tests.

use std::os::raw::{c_int, c_ulong, c_void};

#[repr(C)]
struct SbcT {
    flags: c_ulong,
    frequency: u8,
    blocks: u8,
    subbands: u8,
    mode: u8,
    allocation: u8,
    bitpool: u8,
    endian: u8,
    priv_: *mut c_void,
    priv_alloc_base: *mut c_void,
}

extern "C" {
    fn sbc_init(sbc: *mut SbcT, flags: c_ulong) -> c_int;
    fn sbc_decode(
        sbc: *mut SbcT,
        input: *const c_void,
        input_len: usize,
        output: *mut c_void,
        output_len: usize,
        written: *mut usize,
    ) -> isize;
    fn sbc_encode(
        sbc: *mut SbcT,
        input: *const c_void,
        input_len: usize,
        output: *mut c_void,
        output_len: usize,
        written: *mut isize,
    ) -> isize;
    fn sbc_finish(sbc: *mut SbcT);
}

const SBC_LE: u8 = 0x00;
const SBC_MODE_MONO: u8 = 0x00;
const SBC_MODE_JOINT_STEREO: u8 = 0x03;
const SBC_FREQ_44100: u8 = 0x02;
const SBC_BLK_16: u8 = 0x03;
const SBC_SB_8: u8 = 0x01;
const SBC_AM_LOUDNESS: u8 = 0x00;

/// Max PCM bytes of one SBC frame: 16 blocks * 8 subbands * 2 channels * 2 bytes.
pub const MAX_FRAME_PCM_BYTES: usize = 512;
/// Largest bitpool for 8 subbands in stereo.
const MAX_BITPOOL: usize = 250;
/// Largest encoded frame the encoder makes (joint stereo, 8 subbands, 16 blocks): a 4-byte
/// header, 8 bytes of scale factors, then the join bits and the samples.
const MAX_FRAME_BYTES: usize = 4 + 8 + (8 + 16 * MAX_BITPOOL).div_ceil(8);

pub struct Decoder {
    sbc: Box<SbcT>,
}

// libsbc state is only touched from the owning thread.
unsafe impl Send for Decoder {}

/// A libsbc state, little-endian PCM.
fn new_sbc() -> Box<SbcT> {
    let mut sbc = Box::new(SbcT {
        flags: 0,
        frequency: 0,
        blocks: 0,
        subbands: 0,
        mode: 0,
        allocation: 0,
        bitpool: 0,
        endian: 0,
        priv_: std::ptr::null_mut(),
        priv_alloc_base: std::ptr::null_mut(),
    });
    unsafe {
        sbc_init(sbc.as_mut(), 0);
    }
    sbc.endian = SBC_LE;
    sbc
}

impl Decoder {
    pub fn new() -> Self {
        Decoder { sbc: new_sbc() }
    }

    /// Decode one SBC frame. Returns (bytes consumed, PCM bytes written).
    pub fn decode_frame(&mut self, input: &[u8], out: &mut [u8]) -> Option<(usize, usize)> {
        let mut written: usize = 0;
        let consumed = unsafe {
            sbc_decode(
                self.sbc.as_mut(),
                input.as_ptr() as *const c_void,
                input.len(),
                out.as_mut_ptr() as *mut c_void,
                out.len(),
                &mut written,
            )
        };
        if consumed <= 0 {
            None
        } else {
            Some((consumed as usize, written))
        }
    }

    pub fn sample_rate(&self) -> u32 {
        match self.sbc.frequency {
            0 => 16000,
            1 => 32000,
            2 => 44100,
            _ => 48000,
        }
    }

    pub fn channels(&self) -> u32 {
        if self.sbc.mode == SBC_MODE_MONO {
            1
        } else {
            2
        }
    }

    pub fn bitpool(&self) -> u8 {
        self.sbc.bitpool
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { sbc_finish(self.sbc.as_mut()) }
    }
}

/// The encoder of the fake phone: 44.1 kHz, joint stereo, 16 blocks, 8 subbands, as phones send.
pub struct Encoder {
    sbc: Box<SbcT>,
}

// libsbc state is only touched from the owning thread.
unsafe impl Send for Encoder {}

impl Encoder {
    /// PCM bytes of one frame: interleaved 16-bit stereo.
    pub const FRAME_PCM_BYTES: usize = MAX_FRAME_PCM_BYTES;
    /// Samples per channel in one frame.
    pub const FRAME_SAMPLES: usize = 128;
    pub const SAMPLE_RATE: u32 = 44100;

    pub fn new(bitpool: u8) -> Self {
        let mut sbc = new_sbc();
        sbc.frequency = SBC_FREQ_44100;
        sbc.mode = SBC_MODE_JOINT_STEREO;
        sbc.blocks = SBC_BLK_16;
        sbc.subbands = SBC_SB_8;
        sbc.allocation = SBC_AM_LOUDNESS;
        sbc.bitpool = bitpool;
        Encoder { sbc }
    }

    /// One SBC frame from `FRAME_PCM_BYTES` of PCM.
    pub fn encode_frame(&mut self, pcm: &[u8]) -> Option<Vec<u8>> {
        let mut out = vec![0u8; MAX_FRAME_BYTES];
        let mut written: isize = 0;
        let used = unsafe {
            sbc_encode(
                self.sbc.as_mut(),
                pcm.as_ptr() as *const c_void,
                pcm.len(),
                out.as_mut_ptr() as *mut c_void,
                out.len(),
                &mut written,
            )
        };
        if used <= 0 || written <= 0 {
            return None;
        }
        out.truncate(written as usize);
        Some(out)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe { sbc_finish(self.sbc.as_mut()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_encoder_makes_the_decoder_reads() {
        let mut enc = Encoder::new(35);
        let frame = enc.encode_frame(&[0u8; Encoder::FRAME_PCM_BYTES]).unwrap();
        let mut dec = Decoder::new();
        let mut pcm = [0u8; MAX_FRAME_PCM_BYTES];
        assert_eq!(dec.decode_frame(&frame, &mut pcm), Some((frame.len(), Encoder::FRAME_PCM_BYTES)));
        assert_eq!((dec.sample_rate(), dec.channels(), dec.bitpool()), (44100, 2, 35));
    }

    #[test]
    fn the_largest_frame_fits() {
        let mut enc = Encoder::new(MAX_BITPOOL as u8);
        let frame = enc.encode_frame(&[0u8; Encoder::FRAME_PCM_BYTES]).unwrap();
        assert!(frame.len() <= MAX_FRAME_BYTES);
    }
}
