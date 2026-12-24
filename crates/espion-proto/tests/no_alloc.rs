//! Encoding and decoding every camera stream message allocates nothing: the firmware has no
//! allocator. A counting global allocator watches this test's thread.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

use espion_proto::cam::{
    Blob, CHUNK_MAX, CamError, CameraSettings, Counters, DetectSettings, DetectState, DetectTiming,
    EncodeSpan, EncoderState, Encoding, Format, FrameBlobs, FrameChunk, FrameSync, FrameTiming,
    ImuState, JpegRefusal, LedSettings, LedState, LedStatus, MAX_DATAGRAM, Message, ModeInfo, Op,
    Origin, PpsMode, PpsState, PtpClock, PtpPort, PtpRollover, PtpSource, PtpStamps, PtpState,
    PtpTransport, Readout, Reply, Request, Response, Span, State, StreamSettings, TestPattern,
    pack_blobs,
};

struct Counting;

thread_local! {
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

// SAFETY: forwards to the system allocator; the counter is a const thread-local `Cell`,
// which allocates nothing.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.with(|a| a.set(a.get() + 1));
        // SAFETY: same contract as the caller's.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: same contract as the caller's.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.with(|a| a.set(a.get() + 1));
        // SAFETY: same contract as the caller's.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

fn allocations() -> usize {
    ALLOCATIONS.with(Cell::get)
}

#[test]
fn encode_and_decode_allocate_nothing() {
    let camera = CameraSettings {
        format: Format::Raw10,
        width: 1280,
        height: 800,
        readout: Readout::Crop,
        origin: Some(Origin { x: 0, y: 0 }),
        rate_mhz: 120_000,
        tolerance_mhz: 500,
        exposure_lines: 100,
        gain_sixteenths: 32,
        test_pattern: TestPattern::Bars,
        auto_exposure: true,
    };
    let stream = StreamSettings {
        enabled: true,
        encoding: Encoding::Raw10,
        max_fps: 30,
        jpeg_quality: 90,
        auto_quality: true,
        max_kbps: 25_000,
    };
    let state = State {
        camera,
        stream,
        mode: ModeInfo {
            sensor_clock_mhz: 80,
            exceeds_datasheet_clock: false,
            hts: 728,
            vts: 914,
            psv: true,
            frame_rate_mhz: 120_049,
            rate_error_mhz: 49,
            max_exposure_lines: 889,
            line_ns: 9100,
            frame_bytes: 1_280_000,
        },
        generation: 3,
        counters: Counters::default(),
        encoder: EncoderState {
            quality: 74,
            frame_len: 45_123,
            encode_us: 5_986,
            errors: 1,
            frames_skipped: 2,
        },
        uptime_us: 12_345_678,
        timing: Some(FrameTiming {
            frame: 41,
            encode: Some(EncodeSpan {
                start_us: -6_200,
                input_end_us: 420,
                end_us: 610,
            }),
            send: Span {
                start_us: 6_050,
                end_us: 9_950,
            },
        }),
        detect: DetectState {
            settings: DetectSettings::DEFAULT,
            threshold: 300,
            background_median: 9,
            background_sigma: 2,
            detect_us_mean: 4_100,
            detect_us_max: 4_600,
            frames_detected: 1_000,
            frames_skipped: 3,
            frames_cut: 1,
            blobs_dropped: 0,
            blobs_filtered: 12,
            fault: false,
            available: true,
        },
        ptp: Some(PtpState {
            port: PtpPort::Slave,
            grandmaster: [0x02, 0x11, 0x22, 0xff, 0xfe, 0x33, 0x44, 0x55],
            offset_ns: Some(-17),
            mean_delay_ns: Some(2_050),
            freq_ppb: -3_400,
            steps: 1,
            clock: PtpClock {
                source: PtpSource::PllF80m,
                rollover: PtpRollover::Digital,
                increment_ps: 13_000,
            },
            transport: PtpTransport::Udp6LinkLocal,
            stamps: PtpStamps {
                tx_event: 160,
                rx_event: 320,
                tx_missing: 0,
                rx_missing: 1,
                unclaimed: 2,
            },
            pps: Some(PpsState {
                gpio: 22,
                mode: PpsMode::Fixed { ctrl: 0 },
                tick_ps: 25_000,
                captures: 20,
                spacing_min_ticks: 39_999_999,
                spacing_max_ticks: 40_000_001,
            }),
        }),
        mac: [0x30, 0xed, 0xa0, 0x12, 0x34, 0x56],
        imu: Some(ImuState {
            gravity_ug: [12_000, 998_000, -40_000],
            bumps: 3,
        }),
        chip_temp_mc: Some(48_420),
        leds: Some(LedState {
            settings: LedSettings { enabled: true },
            status: LedStatus::On,
            pulse_ns: 491_400,
            supply_permille: 615,
            headroom_mv: 740,
            pulses: 12_345,
        }),
    };
    let data = [0x5Au8; CHUNK_MAX];
    let frame_len = Encoding::Raw10.frame_bytes(1280, 800).unwrap() as u32;
    let jpeg_len = 45_123u32;
    let mut packed = [0u8; 3 * espion_proto::cam::BLOB_BYTES];
    let (blob_bytes, all) = pack_blobs(
        (0..3u32).map(|i| Blob {
            id: i + 1,
            x: 100 * 256 + i,
            y: 200 * 256 + i,
            width: 384,
            flux: 2_000 + i,
            area: 12,
            peak: 230,
        }),
        &mut packed,
    );
    assert!(all);
    let messages = [
        Message::Request(Request {
            seq: 1,
            op: Op::GetState,
        }),
        Message::Request(Request {
            seq: 2,
            op: Op::SetCamera(camera),
        }),
        Message::Request(Request {
            seq: 3,
            op: Op::SetStream(stream),
        }),
        Message::Request(Request {
            seq: 4,
            op: Op::Poll,
        }),
        Message::Request(Request {
            seq: 6,
            op: Op::SetDetect(DetectSettings::DEFAULT),
        }),
        Message::Request(Request {
            seq: 7,
            op: Op::SetLeds(LedSettings { enabled: true }),
        }),
        Message::Blobs(FrameBlobs {
            frame: 79,
            generation: 4,
            timestamp_us: 12_016_000,
            format: Format::Raw10,
            width: 1280,
            height: 800,
            threshold: 300,
            detect_us: 4_100,
            timing: DetectTiming {
                strips_lead_us: 6_300,
                strips_end_us: 180,
                published_us: 420,
                queued_us: 900,
                measure_us: 160,
                strips: 13,
                strip_lines: 64,
                late_strips: 0,
                start_max_us: 15,
                detect_max_us: 330,
                copy_wait_max_us: 4,
                hold_max_us: 360,
                hold_budget_us: 900,
            },
            flags: FrameBlobs::AUTO_THRESHOLD,
            sync: Some(FrameSync {
                k: 215_000_000_000,
                capture_ns: 1_791_666_666_666_667,
                locked: true,
            }),
            blobs: &packed[..blob_bytes],
        }),
        Message::Response(Response {
            seq: 4,
            reply: Reply::State(state),
        }),
        Message::Response(Response {
            seq: 2,
            reply: Reply::Error(CamError::Exposure { max_lines: 889 }),
        }),
        Message::Chunk(FrameChunk {
            frame: 77,
            generation: 3,
            encoding: Encoding::Raw10,
            width: 1280,
            height: 800,
            timestamp_us: 12_000_000,
            frame_len,
            offset: CHUNK_MAX as u32 * 5,
            data: &data,
        }),
        Message::Response(Response {
            seq: 5,
            reply: Reply::Error(CamError::Jpeg {
                reason: JpegRefusal::Size,
                format: Format::Raw8,
                width: 1280,
                height: 802,
            }),
        }),
        Message::Chunk(FrameChunk {
            frame: 78,
            generation: 4,
            encoding: Encoding::Jpeg,
            width: 1280,
            height: 800,
            timestamp_us: 12_008_000,
            frame_len: jpeg_len,
            offset: CHUNK_MAX as u32 * 2,
            data: &data,
        }),
    ];

    let mut buf = [0u8; MAX_DATAGRAM];
    let before = allocations();
    for msg in &messages {
        let len = msg.encode(&mut buf).unwrap().len();
        let back = Message::decode(&buf[..len]).unwrap();
        assert!(back == *msg);
    }
    assert_eq!(allocations() - before, 0);
}
