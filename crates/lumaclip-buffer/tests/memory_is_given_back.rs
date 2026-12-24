//! A replay in memory takes hundreds of megabytes while a game runs. When the ring is cleared,
//! Windows has to get them back. In a file of its own, because the memory of the whole program
//! is looked at and no other test may use any meanwhile.
#![cfg(windows)]

use lumaclip_buffer::{open_split, GopChunk, StoredAudioPacket, StoredVideoPacket};
use lumaclip_core::{ColorSpaceEpoch, HdrLightStats, RingStorageMode, VideoCodec};
use std::path::Path;

#[repr(C)]
#[derive(Default)]
struct ProcessMemoryCountersEx {
    size: u32,
    page_faults: u32,
    /// Peak and current working set, four pool quotas, current and peak page file use.
    others: [usize; 8],
    private_bytes: usize,
}

extern "system" {
    fn GetCurrentProcess() -> isize;
    fn K32GetProcessMemoryInfo(process: isize, counters: *mut ProcessMemoryCountersEx, size: u32) -> i32;
}

/// Memory that belongs to this program alone, in MB.
fn used_mb() -> usize {
    let size = std::mem::size_of::<ProcessMemoryCountersEx>() as u32;
    let mut counters = ProcessMemoryCountersEx { size, ..Default::default() };
    assert_ne!(unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) }, 0);
    counters.private_bytes / (1024 * 1024)
}

/// Three seconds at about 20 Mbit/s: pictures of all sizes, and the sound of four tracks.
fn piece(id: u64) -> GopChunk {
    let start = id as i64 * 3_000_000;
    GopChunk {
        gop_id: id,
        start_pts_us: start,
        end_pts_us: start + 3_000_000,
        width: 2560,
        height: 1440,
        fps: 60,
        codec: VideoCodec::Av110Bit,
        color_epoch: ColorSpaceEpoch::SdrRec709,
        hdr_stats: HdrLightStats::default(),
        sequence_header: vec![0x0A, 0x0E, 0, 0, 0],
        video_packets: (0..180)
            .map(|n| StoredVideoPacket {
                data: vec![1; if n == 0 { 400_000 } else { 2_000 + (n * 48_271) % 78_000 }],
                pts_us: start + n as i64 * 1_000_000 / 60,
                duration_us: 16_667,
                is_keyframe: n == 0,
            })
            .collect(),
        audio_packets: (0..560)
            .map(|n| StoredAudioPacket {
                track_index: (n % 4) as u8,
                track_name: "Game".into(),
                data: vec![2; 300 + n % 200],
                pts_us: start + n as i64 / 4 * 21_333,
                duration_us: 21_333,
            })
            .collect(),
        markers: vec![],
    }
}

#[test]
fn a_cleared_ring_in_memory_gives_its_memory_back_to_windows() {
    let (mut writer, _snapshotter) =
        open_split(RingStorageMode::RamOnly, Path::new("unused"), 60, 20_000).unwrap();
    let empty = used_mb();
    for _ in 0..2 {
        // Half again as many as it keeps, so that old pieces have gone in between.
        (0..30).for_each(|id| writer.push_gop(piece(id)).unwrap());
        let full = used_mb();
        writer.clear();
        let cleared = used_mb();
        assert!(full > empty + 100, "{empty} MB, then {full} MB: this test shows nothing");
        assert!(cleared < empty + 15, "{cleared} MB are still in use, from {empty} MB to {full} MB");
    }
}
