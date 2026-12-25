//! TGA the way every program reads it: rows from the bottom up, not packed.

use super::Plan;
use super::sheet::Sheet;
use rayon::prelude::*;
use std::sync::atomic::AtomicBool;

pub fn encode(sheet: &Sheet, _: &Plan, _: &AtomicBool) -> Result<Vec<u8>, String> {
    let [Ok(width), Ok(height)] = sheet.size.map(u16::try_from) else {
        return Err("TGA can't be wider or higher than 65535 pixels".into());
    };
    let samples = sheet.eight()?;
    let channels = sheet.channels;
    let mut head = [0; 18];
    head[2] = if channels == 1 { 3 } else { 2 };
    head[12..14].copy_from_slice(&width.to_le_bytes());
    head[14..16].copy_from_slice(&height.to_le_bytes());
    head[16] = channels as u8 * 8;
    head[17] = if channels == 4 { 8 } else { 0 };
    // Two offsets to more about the picture, which there isn't, and a
    // signature for programs that don't go by a file's name.
    let end = b"\0\0\0\0\0\0\0\0TRUEVISION-XFILE.\0";

    let mut out = bytemuck::zeroed_vec(head.len() + samples.len() + end.len());
    out[..18].copy_from_slice(&head);
    let (pixels, last) = out[18..].split_at_mut(samples.len());
    last.copy_from_slice(end);
    pixels
        .par_chunks_exact_mut(sheet.row())
        .rev()
        .zip(samples.par_chunks_exact(sheet.row()))
        .for_each(|(out, row)| {
            out.copy_from_slice(row);
            if channels > 1 {
                out.chunks_exact_mut(channels).for_each(|p| p.swap(0, 2));
            }
        });
    Ok(out)
}
