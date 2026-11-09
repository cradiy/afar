use std::{
    fs::{self, File},
    os::unix::process::CommandExt,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use rustix::{
    event::{PollFd, PollFlags, poll},
    process::{Pid, PidfdFlags, Signal, kill_process_group, pidfd_open},
};

use super::marker;

const PRIMARY_TEXT: &str = "ElaraSelectionProbe";

struct Program(Option<Child>);
impl Drop for Program {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = kill_process_group(Pid::from_raw(child.id() as i32).unwrap(), Signal::KILL);
            let _ = child.wait();
        }
    }
}

fn diagnostic(log: &Path) -> String {
    format!(
        "{}\nElara / input method:\n{}",
        fs::read_to_string(log).unwrap(),
        fs::read_to_string(log.parent().unwrap().join("elara.log")).unwrap()
    )
}

fn wait(program: &mut Program, log: &Path, predicate: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !predicate() {
        if let Some(status) = program.0.as_mut().unwrap().try_wait().unwrap() {
            program.0 = None;
            panic!(
                "Kitty exited before acceptance: {status}; {}",
                diagnostic(log)
            );
        }
        assert!(
            Instant::now() < deadline,
            "Kitty acceptance timed out: {}",
            diagnostic(log)
        );
        thread::sleep(Duration::from_millis(2));
    }
}

fn presented_frame(trace: &str) -> bool {
    trace
        .lines()
        .filter_map(|line| {
            line.split_once(".frame(new id ")?
                .1
                .split_once(')')
                .map(|(callback, _)| callback)
        })
        .any(|callback| {
            trace
                .lines()
                .any(|line| line.contains(&format!("{callback}.done(")))
        })
}

fn output_dimensions(trace: &str) -> Option<&str> {
    trace
        .lines()
        .filter_map(|line| {
            line.contains("zxdg_output_v1#").then_some(())?;
            let (_, size) = line.split_once(".logical_size(")?;
            Some(size.split_once(')')?.0)
        })
        .next_back()
}

pub(super) fn run(socket: &Path, directory: &Path) {
    let Some(executable) = std::env::var_os("ELARA_NATIVE_KITTY") else {
        return;
    };
    assert!(
        std::env::var_os("ELARA_NATIVE_INPUT_METHOD").is_some(),
        "Kitty Chinese acceptance requires the owned Mirix service"
    );
    let ready = directory.join("kitty.ready");
    let received = directory.join("kitty.received");
    let log = directory.join("kitty.log");
    let input_log = directory.join("elara.log");
    let input_start = fs::read_to_string(&input_log).unwrap().len();
    let output = File::create(&log).unwrap();
    let mut command = Command::new(executable);
    command.args([
        "--config",
        "NONE",
        "--class",
        "elara-native-acceptance",
        "--title",
        "Elara native input acceptance",
    ]);
    for option in [
        "linux_display_server=wayland",
        "hide_window_decorations=yes",
        "confirm_os_window_close=0",
        "remember_window_size=no",
        "initial_window_width=400",
        "initial_window_height=200",
        "font_family=Adwaita Mono",
        "shell_integration=disabled",
        "enable_audio_bell=no",
    ] {
        command.args(["--override", option]);
    }
    command.args(["/bin/bash", "--noprofile", "--norc", "-c", "printf '\\033[2J\\033[H%s\\n' \"$3\"; : > \"$1\"; for round in 1 2 3; do IFS= read -r typed; printf '%s\\n' \"$typed\" >> \"$2\"; done; if [ \"$ELARA_NATIVE_REVIEW\" = 1 ]; then printf '\\nChinese input reached the PTY. Interactive review session.\\n'; exec /bin/bash --noprofile --norc -i; fi", "elara-input"])
        .arg(&ready).arg(&received).arg(PRIMARY_TEXT)
        .env("WAYLAND_DISPLAY", socket).env("WAYLAND_DEBUG", "client")
        .env("XDG_CONFIG_HOME", directory.join("kitty-config"))
        .env("XDG_CACHE_HOME", directory.join("kitty-cache"))
        .env("XDG_DATA_HOME", directory.join("kitty-data"))
        .env("XDG_STATE_HOME", directory.join("kitty-state"))
        .env_remove("WAYLAND_SOCKET").env_remove("DISPLAY")
        .env_remove("KITTY_LISTEN_ON").env_remove("KITTY_WINDOW_ID")
        .env_remove("XDG_ACTIVATION_TOKEN")
        .stdin(Stdio::null()).stdout(Stdio::from(output.try_clone().unwrap()))
        .stderr(Stdio::from(output)).process_group(0);
    let mut program = Program(Some(command.spawn().unwrap()));
    wait(&mut program, &log, || {
        let trace = fs::read_to_string(&log).unwrap();
        ready.exists()
            && trace.contains("zwp_text_input_v3")
            && trace.contains(".enable(")
            && trace.contains(".create_immed(")
            && presented_frame(&trace)
            && fs::read_to_string(&input_log).unwrap()[input_start..]
                .lines()
                .any(|line| {
                    line.contains("zwp_input_method_keyboard_grab_v2") && line.contains(".keymap(")
                })
    });
    let trace = fs::read_to_string(&log).unwrap();
    let dimensions = output_dimensions(&trace).expect("Kitty must receive the logical output size");
    let configure = format!(".configure({dimensions},");
    let buffer = format!(", {dimensions},");
    let resize_start = trace.len();
    marker("KITTY_MAXIMIZE");
    wait(&mut program, &log, || {
        let trace = fs::read_to_string(&log).unwrap();
        let trace = &trace[resize_start..];
        trace.contains(&configure) && trace.contains(&buffer) && presented_frame(trace)
    });
    if std::env::var("ELARA_NATIVE_OUTPUT_CHANGE").as_deref() == Ok("1") {
        let start = fs::read_to_string(&log).unwrap().len();
        marker("KITTY_OUTPUT_CHANGE");
        wait(&mut program, &log, || {
            let trace = fs::read_to_string(&log).unwrap();
            let trace = &trace[start..];
            let Some(size) = output_dimensions(trace).filter(|size| *size != dimensions) else {
                return false;
            };
            trace.contains(".global_remove(")
                && trace.contains(&format!(".configure({size}, array[8])"))
                && trace.contains(&format!(", {size},"))
                && presented_frame(trace)
        });
        let trace = fs::read_to_string(&log).unwrap();
        assert!(
            !trace[start..]
                .lines()
                .any(|line| { line.contains("wl_keyboard#") && line.contains(".leave(") }),
            "connected output changes must preserve terminal keyboard focus"
        );
    }
    let selection_start = fs::read_to_string(&log).unwrap().len();
    marker("KITTY_SELECT");
    wait(&mut program, &log, || {
        let trace = fs::read_to_string(&log).unwrap();
        let trace = &trace[selection_start..];
        trace.contains(".set_selection(zwp_primary_selection_source_v1#")
            && trace.contains(".selection(zwp_primary_selection_offer_v1#")
    });
    marker("KITTY_PASTE");
    wait(&mut program, &log, || {
        let trace = fs::read_to_string(&log).unwrap();
        trace[selection_start..]
            .lines()
            .any(|line| line.contains("wl_pointer#") && line.contains(", 274, 0)"))
    });
    marker("KITTY_PRIMARY_RETURN");
    wait(&mut program, &log, || {
        fs::read_to_string(&received).is_ok_and(|text| text == format!("{PRIMARY_TEXT}\n"))
    });
    for (round, phases, space, enter) in [
        (
            1,
            ["KITTY_N", "KITTY_I", "KITTY_H", "KITTY_A", "KITTY_O"],
            "KITTY_SPACE",
            "KITTY_RETURN",
        ),
        (
            2,
            [
                "KITTY_REMAP_N",
                "KITTY_REMAP_I",
                "KITTY_REMAP_H",
                "KITTY_REMAP_A",
                "KITTY_REMAP_O",
            ],
            "KITTY_REMAP_SPACE",
            "KITTY_REMAP_RETURN",
        ),
    ] {
        let frame_start = fs::read_to_string(&input_log).unwrap().len();
        let commit_start = fs::read_to_string(&log).unwrap().len();
        for phase in phases {
            let previous = fs::read_to_string(&log)
                .unwrap()
                .matches(".preedit_string(")
                .count();
            marker(phase);
            wait(&mut program, &log, || {
                fs::read_to_string(&log)
                    .unwrap()
                    .matches(".preedit_string(")
                    .count()
                    > previous
            });
        }
        wait(&mut program, &log, || {
            let input = fs::read_to_string(&input_log).unwrap();
            let Some((_, popup)) = input.split_once(".get_input_popup_surface(") else {
                return false;
            };
            let Some((_, surface)) = popup.split_once(", ") else {
                return false;
            };
            let Some((surface, _)) = surface.split_once(')') else {
                return false;
            };
            let trace = &input[frame_start..];
            trace.contains(&format!("{surface}.attach(wl_buffer#")) && presented_frame(trace)
        });
        // Each round must present on the original role, including after unmap.
        assert_eq!(
            fs::read_to_string(&input_log)
                .unwrap()
                .matches(".get_input_popup_surface(")
                .count(),
            1
        );
        let hidden_start = fs::read_to_string(&input_log).unwrap().len();
        marker(space);
        wait(&mut program, &log, || {
            fs::read_to_string(&log).unwrap()[commit_start..].contains(".commit_string(\"你好\")")
                && fs::read_to_string(&input_log).unwrap()[hidden_start..]
                    .contains(".attach(nil, 0, 0)")
        });
        marker(enter);
        wait(&mut program, &log, || {
            fs::read_to_string(&received).is_ok_and(|text| text.lines().count() == round + 1)
        });
    }
    if std::env::var("ELARA_NATIVE_REVIEW").as_deref() == Ok("1") {
        wait(&mut program, &log, || received.exists());
        assert_eq!(
            fs::read_to_string(&received).unwrap(),
            format!("{PRIMARY_TEXT}\n你好\n你好\n")
        );
        fs::write(
            directory.join("interaction.kdl"),
            include_str!("../../src/config/default.kdl"),
        )
        .unwrap();
        marker("KITTY_REVIEW");
        let child = program.0.as_ref().unwrap();
        let finished = pidfd_open(
            Pid::from_raw(child.id() as i32).unwrap(),
            PidfdFlags::empty(),
        )
        .unwrap();
        let input = std::io::stdin();
        let mut ready = [
            PollFd::new(&input, PollFlags::IN),
            PollFd::new(&finished, PollFlags::IN),
        ];
        poll(&mut ready, None).unwrap();
        if ready[1].revents().contains(PollFlags::IN) {
            let status = program.0.as_mut().unwrap().wait().unwrap();
            program.0 = None;
            assert!(
                status.success(),
                "review terminal exited: {status}; {}",
                diagnostic(&log)
            );
        } else {
            let mut control = String::new();
            input.read_line(&mut control).unwrap();
        }
        return;
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = program.0.as_mut().unwrap().try_wait().unwrap() {
            program.0 = None;
            assert!(
                status.success(),
                "Kitty failed: {status}; {}",
                fs::read_to_string(&log).unwrap()
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Kitty did not finish: {}",
            fs::read_to_string(&log).unwrap()
        );
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        fs::read_to_string(received).unwrap(),
        format!("{PRIMARY_TEXT}\n你好\n你好\n"),
        "composed Unicode must reach the real terminal PTY"
    );
    println!("native session: Kitty DMA-BUF, primary selection and Mirix input to the PTY passed");
}
