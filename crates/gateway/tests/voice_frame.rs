use gateway::websocket::voice_frame::{downlink, parse_uplink};
use tsproto::transport::voice::OpusCodec;

// GatewayCompatibilityTest.uplinkVoiceParserAcceptsCodec4and5IncludingStop
#[test]
fn uplink_voice_parser_accepts_codec4_and_5_including_stop() {
    let speech = parse_uplink(&[1, 4, 7, 8]).unwrap();
    assert_eq!(speech.codec, OpusCodec::Voice);
    assert_eq!(speech.opus, &[7, 8]);
    let stop = parse_uplink(&[1, 5]).unwrap();
    assert_eq!(stop.codec, OpusCodec::Music);
    assert!(stop.opus.is_empty());
    for bad in [&[][..], &[1], &[1, 3], &[2, 4, 0, 1]] {
        assert!(parse_uplink(bad).is_none());
    }
}

// GatewayCompatibilityTest.downlinkVoiceAndStopKeepWireFormat
#[test]
fn downlink_voice_and_stop_keep_wire_format() {
    assert_eq!(downlink(4, 0x1234, &[7, 8]), [2, 4, 0x12, 0x34, 7, 8]);
    assert_eq!(downlink(5, 0x1234, &[]), [2, 5, 0x12, 0x34]);
}
