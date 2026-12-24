//! A recording that could not be saved is set aside and may be opened by a much later
//! version. The record below is what versions 1.0.0 to 1.2.1 wrote, byte for byte: it has to
//! open, and a new recording has to be written the same way.

use lumaclip_buffer::{scan_spill_gops, GopSpillFile, GopSpillIter};
use lumaclip_core::{ColorSpaceEpoch, MarkerKind, MasteringDisplayMetadata, VideoCodec};
use std::path::PathBuf;

const HEADER: &str = concat!(
    r#"{"gop_id":41,"start_pts_us":5000000,"end_pts_us":5050000,"width":3840,"height":2160,"#,
    r#""fps":60,"codec":"av110_bit","color_epoch":{"kind":"hdr_rec2020_pq","mastering_display":"#,
    r#"{"red_primary":[0.68,0.32],"green_primary":[0.265,0.69],"blue_primary":[0.15,0.06],"#,
    r#""white_point":[0.3127,0.329],"max_luminance_nits":1000.0,"min_luminance_nits":0.005},"#,
    r#""sdr_white_level_nits":240.0},"hdr_stats":{"max_cll":850,"max_fall":220},"seq_len":3,"#,
    r#""video_meta":[[5000000,16667,true,3],[5016667,16666,false,3]],"#,
    r#""audio_meta":[[0,"Game",4990000,21333,2],[2,"Microphone",5000000,21334,2]],"#,
    r#""markers":[{"id":"pin","timestamp_ms":5010,"kind":"manual_pin","label":null},"#,
    r#"{"id":"spike","timestamp_ms":5020,"kind":"auto_audio_spike","label":"Game Spike"}]}"#,
);
/// Stream header, two pictures, two pieces of sound.
const PAYLOAD: [u8; 13] = [
    0x0A, 0x01, 0x07, 0x32, 0x01, 0x11, 0x32, 0x01, 0x22, 0x21, 0x10, 0x21, 0x11,
];
const CHECKSUM: u32 = 0xA904_AB12;

fn record() -> Vec<u8> {
    let mut bytes = b"LGOP".to_vec();
    bytes.extend_from_slice(&751u32.to_le_bytes());
    bytes.extend_from_slice(&722u32.to_le_bytes());
    bytes.extend_from_slice(HEADER.as_bytes());
    bytes.extend_from_slice(&PAYLOAD);
    bytes.extend_from_slice(&CHECKSUM.to_le_bytes());
    assert_eq!(bytes.len(), 751);
    bytes
}

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("lumaclip_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_recording_an_earlier_version_set_aside_still_opens() {
    let folder = Folder::new("earlier_version");
    let path = folder.0.join("manual_old.luma");
    std::fs::write(&path, [record(), record()].concat()).unwrap();

    let scan = scan_spill_gops(&path).unwrap();
    assert_eq!(scan.readable, 2);
    assert!(scan.read_failure.is_none());

    let piece = GopSpillIter::open(&path).unwrap().next().unwrap().unwrap();
    assert_eq!((piece.gop_id, piece.start_pts_us, piece.end_pts_us), (41, 5_000_000, 5_050_000));
    assert_eq!((piece.width, piece.height, piece.fps), (3840, 2160, 60));
    assert_eq!(piece.codec, VideoCodec::Av110Bit);
    assert_eq!(
        piece.color_epoch,
        ColorSpaceEpoch::HdrRec2020Pq {
            mastering_display: MasteringDisplayMetadata::default(),
            sdr_white_level_nits: 240.0,
        }
    );
    assert_eq!((piece.hdr_stats.max_cll, piece.hdr_stats.max_fall), (850, 220));
    assert_eq!(piece.sequence_header, PAYLOAD[..3]);
    let pictures: Vec<_> = piece
        .video_packets
        .iter()
        .map(|p| (p.pts_us, p.duration_us, p.is_keyframe, p.data.as_slice()))
        .collect();
    assert_eq!(
        pictures,
        [(5_000_000, 16_667, true, &PAYLOAD[3..6]), (5_016_667, 16_666, false, &PAYLOAD[6..9])]
    );
    let sound: Vec<_> = piece
        .audio_packets
        .iter()
        .map(|p| (p.track_index, p.track_name.as_str(), p.pts_us, p.duration_us, p.data.as_slice()))
        .collect();
    assert_eq!(
        sound,
        [
            (0, "Game", 4_990_000, 21_333, &PAYLOAD[9..11]),
            (2, "Microphone", 5_000_000, 21_334, &PAYLOAD[11..13]),
        ]
    );
    let marks: Vec<_> = piece
        .markers
        .iter()
        .map(|m| (m.id.as_str(), m.timestamp_ms, m.kind, m.label.as_deref()))
        .collect();
    assert_eq!(
        marks,
        [
            ("pin", 5_010, MarkerKind::ManualPin, None),
            ("spike", 5_020, MarkerKind::AutoAudioSpike, Some("Game Spike")),
        ]
    );
}

#[test]
fn a_new_recording_is_written_the_way_earlier_versions_wrote_it() {
    let folder = Folder::new("same_bytes");
    let old = folder.0.join("manual_old.luma");
    std::fs::write(&old, record()).unwrap();
    let piece = GopSpillIter::open(&old).unwrap().next().unwrap().unwrap();

    let new = folder.0.join("manual_new.luma");
    let mut recording = GopSpillFile::create(&new).unwrap();
    recording.push_gop(&piece).unwrap();
    recording.push_gop(&piece).unwrap();
    recording.flush().unwrap();
    drop(recording);
    assert_eq!(std::fs::read(&new).unwrap(), [record(), record()].concat());
}
