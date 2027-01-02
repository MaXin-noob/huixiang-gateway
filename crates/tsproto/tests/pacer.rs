use tsproto::{
    command::{
        codec::parse,
        pacer::{CommandPacer, return_code, wait_asked},
    },
    error::ProtocolError as E,
};
#[test]
fn burst_credit_and_opaque_bytes() {
    let mut p = CommandPacer::default();
    for _ in 0..12 {
        p.add(b"clientlist").unwrap();
    }
    let first = p.take(0);
    assert_eq!(first.len(), 10);
    assert_eq!(return_code(&first[0]), Some(&b"pq-0"[..]));
    assert_eq!(p.wait_ms(0), Some(250));
    assert!(p.take(249).is_empty());
    assert_eq!(p.take(250).len(), 1);
    assert_eq!(p.take(500).len(), 1);
    p.add(b"cmd value=\xff return_code=custom").unwrap();
    assert_eq!(p.take(750)[0], b"cmd value=\xff return_code=custom");
}
#[test]
fn flood_refusal_is_only_retry_and_limits() {
    let mut p = CommandPacer::default();
    p.add(b"cmd").unwrap();
    let sent = p.take(0)[0].clone();
    assert!(p.on_error(
        &parse(r"error id=524 return_code=pq-0 extra_msg=wait\s1500\sms").unwrap(),
        0
    ));
    assert_eq!(p.wait_ms(0), Some(1800));
    assert!(p.take(1799).is_empty());
    assert_eq!(p.take(1800)[0], sent);
    assert!(!p.on_error(&parse("error id=1 return_code=pq-0").unwrap(), 1800));
    assert!(p.take(3000).is_empty());
    assert_eq!(wait_asked("wait 2 seconds"), 2000);
    assert_eq!(wait_asked("unknown"), 5000);
    for _ in 0..256 {
        p.add(b"cmd").unwrap();
    }
    assert_eq!(p.add(b"over").unwrap_err(), E::Capacity);
    p.clear();
    assert_eq!(p.wait_ms(5000), None);
}

#[test]
fn pacer_caps_actual_wire_length_and_total_bytes() {
    let mut p = CommandPacer::default();
    assert_eq!(p.add(&vec![b'x'; 1024 * 1024]).unwrap_err(), E::Capacity);
    let mut command = b"cmd return_code=fixture value=".to_vec();
    command.resize(1024 * 1024, b'x');
    for _ in 0..4 {
        p.add(&command).unwrap();
    }
    assert_eq!(p.add(b"overflow").unwrap_err(), E::Capacity);
    p.clear();
    assert!(p.add(b"ok").is_ok());
}
