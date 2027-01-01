use super::{
    clock::{format_duration_es, local_hhmm, local_systemtime, next_clock_deadline, now_ms},
    health::{RconFixOutcome, check_rcon_now, prepare_rcon_fix, rcon_health_info, session_of},
    scheduler::{
        CLOCK_MIN_LEAD_MS, OVERDUE_GRACE_MS, Plan, REMINDER_LEAD_MS, cancel, plan_tick, schedule,
        tick,
    },
    spec::{Entry, Mode, RconHealth, ScheduleSpec, entries_path, load_entries},
};
use crate::{
    manager::{HOST, Manager},
    process, rcon,
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

#[test]
fn spec_validation_ignores_inactive_mode_fields() {
    let clock = ScheduleSpec::from_input(&json!({
        "mode": "clock", "hour": 23, "minute": 30, "repeatDaily": true,
        "hours": 99, "minutes": 59
    }))
    .unwrap();
    assert_eq!(clock.mode, Mode::Clock);
    assert!(clock.repeat_daily && clock.is_daily());
    assert_eq!((clock.hours, clock.minutes), (0, 0));

    let countdown = ScheduleSpec::from_input(&json!({
        "mode": "countdown", "hours": 2, "minutes": 30,
        "repeatDaily": true, "hour": 5, "minute": 10
    }))
    .unwrap();
    assert_eq!(countdown.mode, Mode::Countdown);
    assert!(!countdown.repeat_daily && !countdown.is_daily());
    assert_eq!((countdown.hours, countdown.minutes), (2, 30));
    assert_eq!((countdown.hour, countdown.minute), (0, 0));
}

#[test]
fn spec_validation_rejects_bad_ranges_and_zero_duration() {
    assert!(ScheduleSpec::from_input(&json!({"mode":"countdown","hours":0,"minutes":0})).is_err());
    assert!(ScheduleSpec::from_input(&json!({"mode":"countdown","hours":0,"minutes":60})).is_err());
    assert!(
        ScheduleSpec::from_input(&json!({"mode":"countdown","hours":721,"minutes":0})).is_err()
    );
    assert!(
        ScheduleSpec::from_input(&json!({"mode":"countdown","hours":720,"minutes":1})).is_err()
    );
    assert!(ScheduleSpec::from_input(&json!({"mode":"countdown","hours":-1,"minutes":5})).is_err());
    assert!(ScheduleSpec::from_input(&json!({"mode":"clock","hour":24,"minute":0})).is_err());
    assert!(ScheduleSpec::from_input(&json!({"mode":"clock","hour":23,"minute":60})).is_err());
    assert!(ScheduleSpec::from_input(&json!({"mode":"weird"})).is_err());
}

#[test]
fn clock_deadline_picks_today_or_tomorrow_with_minimum_lead() {
    let now = now_ms();
    let local = local_systemtime(now).unwrap();
    let target_h = ((local.wHour as u32) + 12) % 24;
    let target_m = (local.wMinute as u32 + 5) % 60;
    let deadline = next_clock_deadline(target_h, target_m, now, CLOCK_MIN_LEAD_MS).unwrap();
    assert!(deadline - now >= CLOCK_MIN_LEAD_MS);
    assert_eq!(local_hhmm(deadline), format!("{target_h:02}:{target_m:02}"));

    let same_time = next_clock_deadline(
        local.wHour as u32,
        local.wMinute as u32,
        now,
        CLOCK_MIN_LEAD_MS,
    )
    .unwrap();
    assert!(same_time - now >= 23 * 3_600_000);
}

#[test]
fn duration_formatting_is_natural_spanish() {
    assert_eq!(format_duration_es(0), "1 segundo");
    assert_eq!(format_duration_es(45_000), "45 segundos");
    assert_eq!(format_duration_es(60_000), "1 minuto");
    assert_eq!(format_duration_es(300_000), "5 minutos");
    assert_eq!(format_duration_es(3_600_000), "1 hora");
    assert_eq!(format_duration_es(3_660_000), "1 hora y 1 minuto");
    assert_eq!(format_duration_es(7_200_000), "2 horas");
    assert_eq!(format_duration_es(86_400_000 + 3_600_000), "1 día y 1 hora");
}

fn one_shot_entry(deadline_ms: i64, session: Option<(u32, u64)>) -> Entry {
    Entry {
        spec: ScheduleSpec {
            mode: Mode::Countdown,
            hour: 0,
            minute: 0,
            repeat_daily: false,
            hours: 1,
            minutes: 0,
        },
        deadline_ms,
        session,
        initial_sent: true,
        reminder_sent: false,
        reminder_skipped: false,
        note: None,
        next_retry_ms: 0,
    }
}

#[test]
fn one_shot_reminder_and_shutdown_windows_handle_edge_times() {
    let now = 1_000_000_000i64;
    let session = Some((1234, 5678));

    assert_eq!(
        plan_tick(&one_shot_entry(now + 600_000, session), now, session),
        Plan::None
    );

    match plan_tick(
        &one_shot_entry(now + REMINDER_LEAD_MS, session),
        now,
        session,
    ) {
        Plan::SendReminder { text, .. } => {
            assert!(text.contains("Recordatorio"), "{text}");
            assert!(text.contains("5 minutos"), "{text}");
        }
        other => panic!("expected reminder, got {other:?}"),
    }

    let mut skipped = one_shot_entry(now + 120_000, session);
    skipped.reminder_sent = true;
    skipped.reminder_skipped = true;
    assert_eq!(plan_tick(&skipped, now, session), Plan::None);

    assert_eq!(
        plan_tick(&one_shot_entry(now + 5_000, session), now, session),
        Plan::None
    );

    match plan_tick(&one_shot_entry(now + 120_000, session), now, session) {
        Plan::SendReminder { text, .. } => assert!(text.contains("2 minutos"), "{text}"),
        other => panic!("expected late reminder, got {other:?}"),
    }

    assert!(matches!(
        plan_tick(&one_shot_entry(now - 1_000, session), now, session),
        Plan::Shutdown {
            next_daily: None,
            ..
        }
    ));

    assert!(matches!(
        plan_tick(
            &one_shot_entry(now - OVERDUE_GRACE_MS - 1_000, session),
            now,
            session
        ),
        Plan::Cancel {
            kind: "warning",
            ..
        }
    ));
}

#[test]
fn one_shot_never_shuts_down_a_stopped_or_restarted_process() {
    let now = 1_000_000_000i64;
    let entry = one_shot_entry(now, Some((1234, 5678)));
    assert!(matches!(plan_tick(&entry, now, None), Plan::Cancel { .. }));
    assert!(matches!(
        plan_tick(&entry, now, Some((9999, 5678))),
        Plan::Cancel { .. }
    ));
    assert!(matches!(
        plan_tick(&entry, now, Some((1234, 999999))),
        Plan::Cancel { .. }
    ));
}

#[test]
fn daily_mode_arms_next_day_and_handles_stopped_server() {
    let now = now_ms();
    let tomorrow_h = local_systemtime(now).unwrap().wHour as u32;
    let target_h = (tomorrow_h + 2) % 24;
    let spec = ScheduleSpec {
        mode: Mode::Clock,
        hour: target_h,
        minute: 0,
        repeat_daily: true,
        hours: 0,
        minutes: 0,
    };
    let deadline = next_clock_deadline(target_h, 0, now, CLOCK_MIN_LEAD_MS).unwrap();
    let mut entry = Entry {
        spec,
        deadline_ms: deadline,
        session: Some((111, 222)),
        initial_sent: true,
        reminder_sent: false,
        reminder_skipped: false,
        note: None,
        next_retry_ms: 0,
    };

    assert_eq!(plan_tick(&entry, now, None), Plan::None);

    assert!(matches!(
        plan_tick(&entry, now, Some((333, 444))),
        Plan::SendInitial {
            session: (333, 444),
            ..
        }
    ));

    match plan_tick(&entry, deadline + 1_000, None) {
        Plan::AdvanceDaily { .. } => {}
        other => panic!("expected AdvanceDaily, got {other:?}"),
    }

    entry.session = Some((333, 444));
    match plan_tick(&entry, deadline + 500, Some((333, 444))) {
        Plan::Shutdown {
            session,
            next_daily,
        } => {
            assert_eq!(session, (333, 444));
            let next = next_daily.unwrap();
            assert!(next.deadline_ms > deadline + 500);
            assert!(next.deadline_ms - deadline >= 23 * 3_600_000);
            assert_eq!(local_hhmm(next.deadline_ms), format!("{target_h:02}:00"));
            assert!(!next.initial_sent && !next.reminder_sent && next.session.is_none());
        }
        other => panic!("expected daily Shutdown, got {other:?}"),
    }

    assert!(matches!(
        plan_tick(
            &entry,
            deadline + OVERDUE_GRACE_MS + 5_000,
            Some((333, 444))
        ),
        Plan::AdvanceDaily { .. }
    ));
}

#[test]
fn rcon_health_info_never_shows_ok_for_stale_or_stopped_session() {
    let health = RconHealth {
        checked_at_ms: now_ms(),
        session: Some((10, 20)),
        state: "ok",
        detail: "ok".into(),
    };
    assert_eq!(
        rcon_health_info(Some(&health), Some((10, 20)), false)["state"],
        "ok"
    );
    assert_eq!(
        rcon_health_info(Some(&health), Some((11, 21)), false)["state"],
        "checking"
    );
    assert_eq!(
        rcon_health_info(Some(&health), None, false)["state"],
        "not_running"
    );
    // Background re-probe in flight on same session keeps last known result (no flicker).
    assert_eq!(
        rcon_health_info(Some(&health), Some((10, 20)), true)["state"],
        "ok"
    );
}

mod integration {
    use super::*;
    use crate::rcon::test_support::{MockOpts, spawn_mock};
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    struct TempDirGuard(PathBuf);
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct ChildGuard(Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn new_home(tag: &str) -> (PathBuf, TempDirGuard) {
        let path =
            std::env::temp_dir().join(format!("vrmanager-as-{tag}-{}", rcon::password().unwrap()));
        fs::create_dir_all(&path).unwrap();
        (path.clone(), TempDirGuard(path))
    }

    fn write_rcon_json(server: &crate::manager::Server, enabled: bool, port: u16, password: &str) {
        let path = server.data.join("Settings").join(HOST);
        let mut current: Value = fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_else(|| json!({}));
        current["Rcon"] = json!({
            "Enabled": enabled,
            "BindAddress": "127.0.0.1",
            "Port": port,
            "Password": password,
        });
        crate::manager::write_atomic(&path, &serde_json::to_vec_pretty(&current).unwrap()).unwrap();
    }

    fn spawn_dummy_process(server: &crate::manager::Server, home: &Path) -> ChildGuard {
        fs::create_dir_all(&server.root).unwrap();
        let system_root = std::env::var_os("SystemRoot").unwrap();
        let cmd = PathBuf::from(system_root).join("System32/cmd.exe");
        fs::copy(&cmd, server.executable()).unwrap();
        let child = Command::new(server.executable())
            .args(["/c", "ping", "-n", "45", "127.0.0.1"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        crate::manager::write_atomic(
            &home.join(format!("{}.pid", server.id)),
            child.id().to_string().as_bytes(),
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(80));
        ChildGuard(child)
    }

    #[test]
    fn schedule_rejects_when_stopped_and_when_rcon_unreachable() {
        let mock = spawn_mock(MockOpts {
            password: "pw".into(),
            ..Default::default()
        });
        let (home, _temp) = new_home("stopped");
        let mut manager = Manager::open(home.clone()).unwrap();
        let id = manager.create(&json!({"name":"Uno"})).unwrap()["id"]
            .as_u64()
            .unwrap();
        manager.mark_prepared(id).unwrap();
        let server = manager.server(id).unwrap();
        write_rcon_json(&server, true, mock.port, "pw");
        let state = Arc::new(Mutex::new(manager));

        // Stopped server: rejected before any network traffic.
        let err = schedule(
            &state,
            id,
            &json!({"mode":"countdown","hours":0,"minutes":10}),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("Iniciá el servidor"), "{err}");

        // Dummy process running, but RCON port closed: initial announce fails cleanly.
        let closed_port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let server = state.lock().unwrap().server(id).unwrap();
        write_rcon_json(&server, true, closed_port, "pw");
        let _child = spawn_dummy_process(&server, &home);
        let err = schedule(
            &state,
            id,
            &json!({"mode":"countdown","hours":0,"minutes":10}),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("aviso inicial"), "{err}");
        {
            let m = state.lock().unwrap();
            assert!(m.auto_shutdowns.is_empty());
            assert!(m.auto_shutdown_inflight.is_empty());
            assert!(!m.has_pending_auto_shutdowns());
        }
        assert!(!entries_path(&home).exists());
    }

    #[test]
    fn schedule_announces_persists_cancels_and_preserves_old_on_failure() {
        let mock = spawn_mock(MockOpts {
            password: "pw-secret".into(),
            reply_to_command: false, // exercise version barrier in full flow
            extra_auth_empty: true,
            ..Default::default()
        });
        let (home, _temp) = new_home("ok");
        let mut manager = Manager::open(home.clone()).unwrap();
        let id = manager.create(&json!({"name":"OkTest"})).unwrap()["id"]
            .as_u64()
            .unwrap();
        manager.mark_prepared(id).unwrap();
        let server = manager.server(id).unwrap();
        write_rcon_json(&server, true, mock.port, "pw-secret");
        let _child = spawn_dummy_process(&server, &home);
        let state = Arc::new(Mutex::new(manager));

        let health = check_rcon_now(&state, id).unwrap();
        assert_eq!(health["state"], "ok", "{health}");

        let res = schedule(
            &state,
            id,
            &json!({"mode":"countdown","hours":0,"minutes":30,"repeatDaily":true}),
        )
        .unwrap();
        assert_eq!(res["warning"], false, "{res}");
        let listed = state.lock().unwrap().list();
        let entry = &listed[0]["autoShutdown"];
        assert_eq!(entry["mode"], "countdown");
        assert_eq!(entry["repeatDaily"], false);
        assert_eq!(entry["initialSent"], true);
        assert_eq!(entry["reminderSent"], false);

        let cmds = mock.commands.lock().unwrap().clone();
        assert!(
            cmds.iter()
                .any(|c| c.starts_with("announce ") && c.contains("30 minutos")),
            "commands: {cmds:?}"
        );
        assert!(entries_path(&home).is_file());
        let reopened = Manager::open(home.clone()).unwrap();
        assert_eq!(reopened.auto_shutdowns.len(), 1);
        assert!(reopened.has_pending_auto_shutdowns());

        tick(&state);
        std::thread::sleep(Duration::from_millis(200));
        let announce_count = mock
            .commands
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.starts_with("announce "))
            .count();
        assert_eq!(announce_count, 1);

        // Reconfigure while RCON rejects password: previous schedule must survive.
        let saved_deadline = state.lock().unwrap().auto_shutdowns[&id].deadline_ms;
        let server = state.lock().unwrap().server(id).unwrap();
        write_rcon_json(&server, true, mock.port, "wrong-password");
        let err = schedule(
            &state,
            id,
            &json!({"mode":"countdown","hours":2,"minutes":0}),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("sigue vigente"), "{err}");
        {
            let m = state.lock().unwrap();
            assert_eq!(m.auto_shutdowns[&id].deadline_ms, saved_deadline);
            assert!(m.auto_shutdown_inflight.is_empty());
        }

        // Cancel with broken RCON still removes the schedule locally, flagging warning.
        let cancel_warn = cancel(&state, id).unwrap();
        assert_eq!(cancel_warn["warning"], true);
        assert!(state.lock().unwrap().auto_shutdowns.is_empty());
        assert!(load_entries(&home).is_empty());

        // Restore RCON credentials, schedule again and cancel -> player cancellation notice sent.
        write_rcon_json(&server, true, mock.port, "pw-secret");
        assert!(
            schedule(
                &state,
                id,
                &json!({"mode":"countdown","hours":1,"minutes":0})
            )
            .is_ok()
        );
        let cancel_res = cancel(&state, id).unwrap();
        assert_eq!(cancel_res["warning"], false);
        assert!(state.lock().unwrap().auto_shutdowns.is_empty());
        let cmds = mock.commands.lock().unwrap().clone();
        assert!(
            cmds.iter()
                .any(|c| c.starts_with("announce ") && c.contains("fue cancelado")),
            "commands: {cmds:?}"
        );
    }

    #[test]
    fn rcon_fix_writes_safe_config_backup_and_requests_restart_for_running_server() {
        let (home, _temp) = new_home("fix");
        let mut manager = Manager::open(home.clone()).unwrap();
        let id = manager.create(&json!({"name":"FixTest"})).unwrap()["id"]
            .as_u64()
            .unwrap();
        manager.mark_prepared(id).unwrap();
        let server = manager.server(id).unwrap();
        write_rcon_json(&server, false, 0, "");

        match prepare_rcon_fix(&mut manager, id, false).unwrap() {
            RconFixOutcome::Done(value) => {
                assert_eq!(value["needsStart"], true, "{value}");
            }
            _ => panic!("expected Done for stopped server"),
        }
        let raw_path = server.data.join("Settings").join(HOST);
        let fixed: Value = serde_json::from_str(&fs::read_to_string(&raw_path).unwrap()).unwrap();
        assert_eq!(fixed["Rcon"]["Enabled"], true);
        assert_eq!(fixed["Rcon"]["BindAddress"], "127.0.0.1");
        assert!(fixed["Rcon"]["Port"].as_u64().unwrap() > 0);
        assert!(!fixed["Rcon"]["Password"].as_str().unwrap().is_empty());

        write_rcon_json(&server, false, 25579, "");
        let child = spawn_dummy_process(&server, &home);
        let mut m1 = Manager::open(home.clone()).unwrap();
        match prepare_rcon_fix(&mut m1, id, false).unwrap() {
            RconFixOutcome::Done(value) => {
                assert_eq!(value["requiresConfirmation"], true);
                assert_eq!(value["hadSchedule"], false);
            }
            _ => panic!("expected requiresConfirmation"),
        }
        assert!(process::server_process(child.0.id(), &server.executable()));
        let has_bak = fs::read_dir(server.data.join("Settings"))
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().contains("antes-de-rcon"));
        assert!(has_bak);

        let mut m2 = Manager::open(home.clone()).unwrap();
        match prepare_rcon_fix(&mut m2, id, true).unwrap() {
            RconFixOutcome::Restart(job) => assert_eq!(job.id(), id),
            _ => panic!("expected Restart job"),
        }
        drop(child);
    }

    #[test]
    fn rcon_fix_on_stopped_server_then_mock_rcon_enables_scheduling() {
        let (home, _temp) = new_home("fixstart");
        let mut manager = Manager::open(home.clone()).unwrap();
        let id = manager.create(&json!({"name":"FixStart"})).unwrap()["id"]
            .as_u64()
            .unwrap();
        manager.mark_prepared(id).unwrap();
        let server = manager.server(id).unwrap();
        write_rcon_json(&server, false, 0, "");
        let _ = prepare_rcon_fix(&mut manager, id, false).unwrap();

        let fixed: Value = serde_json::from_str(
            &fs::read_to_string(server.data.join("Settings").join(HOST)).unwrap(),
        )
        .unwrap();
        let port = fixed["Rcon"]["Port"].as_u64().unwrap() as u16;
        let pw = fixed["Rcon"]["Password"].as_str().unwrap().to_owned();
        let mock = spawn_mock(MockOpts {
            password: pw,
            port: Some(port),
            ..Default::default()
        });
        assert_eq!(mock.port, port);

        let _child = spawn_dummy_process(&server, &home);
        let state = Arc::new(Mutex::new(manager));
        assert_eq!(check_rcon_now(&state, id).unwrap()["state"], "ok");
        assert!(
            schedule(
                &state,
                id,
                &json!({"mode":"clock","hour":23,"minute":45,"repeatDaily":true})
            )
            .is_ok()
        );
    }

    #[test]
    fn due_shutdown_claims_job_and_stops_server_via_rcon() {
        let (home, _temp) = new_home("doshut");
        let mut base_manager = Manager::open(home.clone()).unwrap();
        let id = base_manager.create(&json!({"name":"ShutTest"})).unwrap()["id"]
            .as_u64()
            .unwrap();
        base_manager.mark_prepared(id).unwrap();
        let server = base_manager.server(id).unwrap();

        let child_guard = spawn_dummy_process(&server, &home);
        let pid = child_guard.0.id();
        let child_slot = Arc::new(std::sync::Mutex::new(Some(child_guard)));
        let pid_cb = Arc::clone(&child_slot);
        let mock = spawn_mock(MockOpts {
            password: "shutpw".into(),
            close_on_shutdown: true,
            on_shutdown: Some(Arc::new(move || {
                if let Some(mut guard) = pid_cb.lock().unwrap().take() {
                    let _ = guard.0.kill(); // simulate V Rising exiting on shutdown command
                    let _ = guard.0.wait();
                }
            })),
            ..Default::default()
        });
        write_rcon_json(&server, true, mock.port, "shutpw");

        let mut manager = Manager::open(home.clone()).unwrap();
        assert_eq!(manager.pid(&server), Some(pid));
        let session = session_of(&manager, &server).unwrap();
        manager.auto_shutdowns.insert(
            id,
            Entry {
                spec: ScheduleSpec {
                    mode: Mode::Countdown,
                    hour: 0,
                    minute: 0,
                    repeat_daily: false,
                    hours: 0,
                    minutes: 10,
                },
                deadline_ms: now_ms() - 500,
                session: Some(session),
                initial_sent: true,
                reminder_sent: true,
                reminder_skipped: false,
                note: None,
                next_retry_ms: 0,
            },
        );
        manager.persist_auto_shutdowns().unwrap();
        let state = Arc::new(Mutex::new(manager));

        tick(&state);
        {
            let m = state.lock().unwrap();
            assert!(
                m.jobs.contains_key(&id),
                "shutdown job must be claimed immediately"
            );
            assert!(
                !m.has_pending_auto_shutdowns(),
                "one-shot entry consumed on claim"
            );
        }

        for _ in 0..40 {
            if state.lock().unwrap().jobs.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let m = state.lock().unwrap();
        assert!(m.jobs.is_empty());
        assert!(!process::server_process(pid, &server.executable()));
        assert!(!home.join(format!("{id}.pid")).exists());
        let msg = m.messages.get(&id).unwrap();
        assert_eq!(msg.kind, "success");
        assert!(msg.text.contains("guardado"));
        let cmds = mock.commands.lock().unwrap().clone();
        assert!(cmds.iter().any(|c| c.starts_with("shutdown ")));
        drop(child_slot);
    }
}
