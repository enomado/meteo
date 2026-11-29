use core::time::Duration;

use aes_gcm::{
    Aes128Gcm,
    KeyInit,
};
use meteo_core::codec::{
    Encoder,
    EpochMillis,
    HealthRecord,
    Ppm,
    Reading,
};
use meteo_core::datagram::{
    AckSeq,
    BootId,
    DownHeader,
    Header,
    LiveSecs,
    MAX_DATAGRAM,
    Seq,
    ServerSalt,
    UpHeader,
    open_ack,
    plain_area,
    seal,
};
use meteo_core::health::{
    HealthOrder,
    ORDERED_LAYOUT,
    PowerSessionId,
    SNAPSHOT_WORDS,
    Snapshot,
    Word,
};
use meteo_core::recv_window::SeqStatus;
use meteo_core::server::{
    BOOT_IDLE_FORGET,
    HealthChange,
    HealthLog,
    LiveLease,
    Server,
};

fn cipher() -> Aes128Gcm {
    Aes128Gcm::new(&(*b"supersecretkey!1").into())
}

fn reading(t: u64) -> Reading {
    Reading {
        time:      EpochMillis(t),
        pressure:  None,
        baro_temp: None,
        co2:       Some(Ppm(
            400 + u16::try_from(t).expect("test timestamps fit the CO2 field")
        )),
        humidity:  None,
        scd_temp:  None,
    }
}

fn datagram(boot: u32, seq: u32, ack_req: bool) -> Vec<u8> {
    let mut buf = [0u8; MAX_DATAGRAM];
    let mut enc = Encoder::new(plain_area(&mut buf), EpochMillis(u64::from(seq)));
    assert!(enc.push(&reading(u64::from(seq))));
    let plain_len = enc.plain_len();
    let header = Header::Up(UpHeader {
        boot: BootId(boot),
        seq: Seq(seq),
        ack_req,
    });
    let len = seal(&cipher(), header, &mut buf, plain_len);
    buf[..len].to_vec()
}

const T0: Duration = Duration::from_secs(1);

#[test]
fn nothing_to_ack_before_ingest() {
    let mut server = Server::new(cipher(), ServerSalt(1));
    let mut dg = datagram(5, 1, true);
    let inc = server.receive(&mut dg, T0).unwrap();
    assert!(!inc.duplicate);
    assert_eq!(inc.collect().unwrap().readings, vec![reading(1)]);
    // Запись не удалась ⇒ ingested не зван ⇒ подтверждать нечего.
    assert!(server.ack(BootId(5), LiveSecs::OFF).is_none());

    // Повтор той же датаграммы — не дубль: в базе её нет.
    let mut dg = datagram(5, 1, true);
    assert!(!server.receive(&mut dg, T0).unwrap().duplicate);
}

#[test]
fn ack_reports_ingested_window_and_duplicates_are_detected() {
    let mut server = Server::new(cipher(), ServerSalt(9));
    for seq in [1, 3] {
        let mut dg = datagram(5, seq, false);
        let inc = server.receive(&mut dg, T0).unwrap();
        assert!(!inc.duplicate);
        server.ingested(BootId(5), Seq(seq), T0);
    }
    let mut dg = datagram(5, 3, true);
    assert!(server.receive(&mut dg, T0).unwrap().duplicate);

    let mut ack = server.ack(BootId(5), LiveSecs(42)).unwrap();
    let opened = open_ack(&cipher(), &mut ack).unwrap();
    let header = opened.header;
    let ack = opened.ack;
    assert_eq!(header.salt, ServerSalt(9));
    assert_eq!(ack.boot, BootId(5));
    assert_eq!(ack.live_for, LiveSecs(42));
    assert_eq!(ack.window.status(Seq(3)), SeqStatus::Seen);
    assert_eq!(ack.window.status(Seq(2)), SeqStatus::NotSeen);
    assert_eq!(ack.window.status(Seq(1)), SeqStatus::Seen);

    // Номера подтверждений растут: nonce не повторяется.
    let mut next = server.ack(BootId(5), LiveSecs::OFF).unwrap();
    assert!(open_ack(&cipher(), &mut next).unwrap().header.ack_seq > header.ack_seq);
}

#[test]
fn boots_have_separate_windows_and_idle_ones_are_forgotten() {
    let mut server = Server::new(cipher(), ServerSalt(1));
    let mut dg = datagram(5, 1, false);
    server.receive(&mut dg, T0).unwrap();
    server.ingested(BootId(5), Seq(1), T0);

    let mut other = datagram(6, 1, false);
    assert!(!server.receive(&mut other, T0).unwrap().duplicate);

    // Сутки тишины от загрузки 5 — окно забыто, дубль больше не опознать.
    let late = T0 + BOOT_IDLE_FORGET;
    let mut dg = datagram(6, 2, false);
    server.receive(&mut dg, late).unwrap();
    let mut dg = datagram(5, 1, false);
    assert!(!server.receive(&mut dg, late).unwrap().duplicate);
}

#[test]
fn garbage_is_rejected() {
    let mut server = Server::new(cipher(), ServerSalt(1));
    let mut dg = datagram(5, 1, false);
    dg[12] ^= 1;
    assert!(server.receive(&mut dg, T0).is_err());
}

#[test]
fn live_lease() {
    let lease_len = Duration::from_secs(300);
    let mut lease = LiveLease::new();
    assert_eq!(lease.remaining(T0), LiveSecs::OFF);
    lease.request(T0, lease_len);
    assert_eq!(lease.remaining(T0), LiveSecs(300));
    assert_eq!(
        lease.remaining(T0 + Duration::from_millis(100_500)),
        LiveSecs(199)
    );
    // Более ранний запрос срок не укорачивает.
    lease.request(T0.checked_sub(Duration::from_secs(1)).unwrap(), lease_len);
    assert_eq!(lease.remaining(T0), LiveSecs(300));
    assert_eq!(lease.remaining(T0 + lease_len), LiveSecs::OFF);
}

fn health_snapshot(generation: u32, boots: u32, scd_timeouts: u32) -> Snapshot {
    let mut words = [0u32; SNAPSHOT_WORDS];
    for (slot, word) in words.iter_mut().zip(Word::snapshot_fields()) {
        *slot = match word {
            Word::Generation => generation,
            Word::BootTotal => boots,
            Word::Scd41Timeout => scd_timeouts,
            _ => 0,
        };
    }
    Snapshot(words)
}

#[test]
fn health_log_orders_snapshots_per_boot() {
    let mut log = HealthLog::new(ServerSalt(1));
    let first = log.accept(BootId(1), health_snapshot(3, 1, 0)).unwrap();
    assert_eq!(
        first,
        vec![HealthChange {
            word: Word::BootTotal,
            was:  0,
            now:  1,
        }],
        "first snapshot lists every nonzero field"
    );

    let moved = log.accept(BootId(1), health_snapshot(5, 1, 2)).unwrap();
    assert_eq!(moved.len(), 1);
    assert_eq!(moved[0].to_string(), "scd41.timeout +2 (=2)");

    // Опоздавший снимок той же загрузки — пропуск.
    assert!(log.accept(BootId(1), health_snapshot(4, 1, 1)).is_none());
    assert!(log.accept(BootId(1), health_snapshot(5, 1, 2)).is_none());

    // Новая загрузка после reset: журнал продолжен, сравнение с прошлым.
    let after_reset = log.accept(BootId(2), health_snapshot(6, 2, 2)).unwrap();
    assert_eq!(after_reset[0].to_string(), "boot.total +1 (=2)");

    // Подача питания: журнал обнулён ⇒ всё заново, без ложных «−».
    let power_on = log.accept(BootId(3), health_snapshot(1, 1, 0)).unwrap();
    assert_eq!(power_on.len(), 1);
    assert_eq!(power_on[0].to_string(), "boot.total +1 (=1)");

    // Вторая подача питания подряд: `boot.total` не упал (1 → 1), но журнал
    // обнулён — сравнение с прошлой загрузкой дало бы «+4294967293 (=0)».
    log.accept(BootId(3), health_snapshot(2, 1, 3)).unwrap();
    let power_on_again = log.accept(BootId(4), health_snapshot(1, 1, 0)).unwrap();
    assert_eq!(power_on_again.len(), 1);
    assert_eq!(power_on_again[0].to_string(), "boot.total +1 (=1)");
}

#[test]
fn health_log_ignores_snapshots_from_superseded_boots() {
    let mut log = HealthLog::new(ServerSalt(1));
    let a = BootId(7);
    let b = BootId(4);
    log.accept(a, health_snapshot(20, 1, 10)).unwrap();
    log.accept(b, health_snapshot(23, 2, 12)).unwrap();

    // Снимок свежее последнего от A, но сделан до загрузки B.
    assert!(log.accept(a, health_snapshot(21, 1, 11)).is_none());
    let changes = log.accept(b, health_snapshot(24, 2, 13)).unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].to_string(), "scd41.timeout +1 (=13)");

    let power_on = log.accept(BootId(9), health_snapshot(1, 1, 0)).unwrap();
    assert_eq!(power_on.len(), 1);
    assert_eq!(power_on[0].to_string(), "boot.total +1 (=1)");
    assert!(log.accept(a, health_snapshot(22, 1, 12)).is_none());
}

#[test]
fn health_log_ignores_a_first_snapshot_with_an_older_confirmation() {
    let salt = ServerSalt(1);
    let mut log = HealthLog::new(salt);
    let session = PowerSessionId::new([1, 2]).unwrap();
    let record = |snapshot: Snapshot, ack_seq: u32, power_session| {
        HealthRecord {
            layout: ORDERED_LAYOUT,
            words:  snapshot
                .0
                .into_iter()
                .chain(
                    HealthOrder {
                        power_session,
                        confirmation: Some(DownHeader {
                            salt,
                            ack_seq: AckSeq(ack_seq),
                        }),
                    }
                    .to_words(),
                )
                .collect(),
        }
    };
    let a = BootId(7);
    let b = BootId(4);
    let c = BootId(9);

    log.accept_record(b, &record(health_snapshot(23, 2, 12), 2, session))
        .unwrap()
        .unwrap();
    assert!(
        log.accept_record(a, &record(health_snapshot(21, 1, 11), 1, session))
            .unwrap()
            .is_none()
    );
    let next = log
        .accept_record(b, &record(health_snapshot(24, 2, 13), 2, session))
        .unwrap()
        .unwrap();
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].to_string(), "scd41.timeout +1 (=13)");

    // После пропущенных загрузок новой сессии boot.total может даже вырасти.
    let new_session = PowerSessionId::new([3, 4]).unwrap();
    let after_power_on = log
        .accept_record(c, &record(health_snapshot(7, 3, 1), 3, new_session))
        .unwrap()
        .unwrap();
    let lines: Vec<_> = after_power_on.iter().map(ToString::to_string).collect();
    assert_eq!(lines, ["boot.total +3 (=3)", "scd41.timeout +1 (=1)"]);
}

#[test]
fn health_values_are_decoded_for_the_log() {
    let change = |word, now| HealthChange { word, was: 0, now }.to_string();
    assert_eq!(
        change(Word::Scd41LastOp, 7),
        "scd41.last_op = 7 (scd41.data_ready)"
    );
    assert_eq!(change(Word::Scd41LastFault, 1), "scd41.last_fault = 1 (timeout)");
    assert_eq!(change(Word::StallTasks, 1), "stall.tasks = 1 (sensor)");
    assert_eq!(change(Word::StallNetStage, 3), "stall.net_stage = 3 (send)");
    assert_eq!(
        change(Word::StallEpochS, 1_760_000_000),
        "stall.epoch_s = 1760000000"
    );
}
