//! Background work and the turns Claude Code takes by itself, from the 2.1.327 transcripts: which
//! tasks count and hold, when a task just ended, and whose turn a `result` ends.

use pandra_harness::{BackgroundTasks, CodecError};

use super::*;

/// The conversation ID the 2.1.327 transcripts were reduced to.
const SESSION: &str = "11111111-2222-4333-8444-555555555555";

/// The `uuid` the 2.1.327 recordings sent their prompt with.
const PROMPT: &str = "11111111-1111-4111-8111-111111111111";

/// The events of background work and turn ends, in order, cut to what these tests compare.
#[derive(Debug, PartialEq)]
enum Seen {
    /// The background work changed: its tasks, and whether a turn of the harness's own runs.
    Work(BackgroundTasks, bool),
    /// The prompt's turn ended.
    Turn(Outcome),
    /// A turn the harness took by itself ended, with its answer.
    FollowUp(Outcome, Option<String>),
}

fn seen(events: &[CodecEvent]) -> Vec<Seen> {
    events
        .iter()
        .filter_map(|event| match event {
            CodecEvent::Background(work) => Some(Seen::Work(work.tasks, work.in_turn)),
            CodecEvent::TurnEnded(end) => Some(Seen::Turn(end.outcome)),
            CodecEvent::FollowUpEnded(end) => Some(Seen::FollowUp(end.outcome, end.answer.clone())),
            _ => None,
        })
        .collect()
}

/// Replays the 2.1.327 transcript `name` with its prompt as ours.
fn replayed(name: &str) -> Replay {
    let lines = transcript_of("2.1.327", name);
    replay(&mut codec(SESSION), &lines, &[submission(PROMPT)])
}

/// A codec that wrote the recorded prompt.
fn prompted() -> ClaudeCodec {
    submitted(SESSION, &submission(PROMPT))
}

/// The recorded lines of the background command's run: its list, the prompt's result, the
/// follow-up's `system/init`, and the follow-up's result.
struct Bash {
    list: String,
    result: String,
    init: String,
    follow_up: String,
}

fn bash() -> Bash {
    let lines = transcript_of("2.1.327", "background-bash");
    Bash {
        list: find_out(&lines, |m| {
            m["subtype"] == "background_tasks_changed" && m["tasks"][0].is_object()
        }),
        result: find_out(&lines, |m| m["type"] == "result" && m["origin"].is_null()),
        init: find_out(&lines, |m| m["subtype"] == "init"),
        follow_up: find_out(&lines, |m| m["type"] == "result" && m["origin"].is_object()),
    }
}

/// Feeds `lines` to `codec` and returns what they caused, cut as [`seen`] cuts it.
fn feed(codec: &mut ClaudeCodec, lines: &[&str]) -> Vec<Seen> {
    lines
        .iter()
        .flat_map(|line| seen(&receive(codec, line)))
        .collect()
}

#[test]
fn a_background_subagent_is_answered_by_a_follow_up() {
    let replay = replayed("background-subagent");
    assert_eq!(
        seen(&replay.events),
        [
            Seen::Work(BackgroundTasks::Running, false),
            Seen::Turn(Outcome::Completed),
            Seen::Work(BackgroundTasks::None, false),
            Seen::Work(BackgroundTasks::None, true),
            Seen::Work(BackgroundTasks::JustEnded, false),
            Seen::FollowUp(
                Outcome::Completed,
                Some(r#"{"word":"PINEAPPLE"}"#.to_owned())
            ),
        ]
    );
    let prompt = replay.turn_ends()[0];
    assert_eq!(prompt.structured, Some(json!({"word": "NONE"})));
    let follow_up = replay
        .events
        .iter()
        .find_map(|event| match event {
            CodecEvent::FollowUpEnded(end) => Some(end),
            _ => None,
        })
        .expect("a follow-up ended");
    assert_eq!(follow_up.submission, None);
    assert_eq!(follow_up.structured, Some(json!({"word": "PINEAPPLE"})));
    let cost = follow_up.usage.cost_usd.expect("a cost");
    assert!(
        (cost - 0.037_554_6).abs() < 1e-9,
        "the follow-up's part of the total, not {cost}"
    );
}

#[test]
fn a_list_that_empties_between_turns_is_not_just_ended() {
    let replay = replayed("background-subagent-command");
    assert_eq!(
        seen(&replay.events),
        [
            Seen::Work(BackgroundTasks::Running, false),
            Seen::Work(BackgroundTasks::Subagents, false),
            Seen::Turn(Outcome::Completed),
            Seen::Work(BackgroundTasks::None, false),
            Seen::Work(BackgroundTasks::Running, false),
            Seen::Work(BackgroundTasks::None, false),
            Seen::Work(BackgroundTasks::None, true),
            Seen::Work(BackgroundTasks::JustEnded, false),
            Seen::FollowUp(
                Outcome::Completed,
                Some(r#"{"word":"PINEAPPLE"}"#.to_owned())
            ),
        ]
    );
}

#[test]
fn a_background_command_holds_until_it_ends() {
    let replay = replayed("background-bash");
    assert_eq!(
        seen(&replay.events),
        [
            Seen::Work(BackgroundTasks::Holding, false),
            Seen::Turn(Outcome::Completed),
            Seen::Work(BackgroundTasks::None, false),
            Seen::Work(BackgroundTasks::None, true),
            Seen::Work(BackgroundTasks::JustEnded, false),
            Seen::FollowUp(
                Outcome::Completed,
                Some(r#"{"word":"PINEAPPLE"}"#.to_owned())
            ),
        ]
    );
}

#[test]
fn a_monitor_watch_holds_through_its_ticks() {
    let replay = replayed("background-monitor");
    assert_eq!(
        seen(&replay.events),
        [
            Seen::Work(BackgroundTasks::Holding, false),
            Seen::Turn(Outcome::Completed),
            Seen::Work(BackgroundTasks::Holding, true),
            Seen::Work(BackgroundTasks::Holding, false),
            Seen::FollowUp(Outcome::Completed, Some(r#"{"word":"tick1"}"#.to_owned())),
            Seen::Work(BackgroundTasks::Holding, true),
            Seen::Work(BackgroundTasks::Holding, false),
            Seen::FollowUp(Outcome::Completed, Some(r#"{"word":"tick2"}"#.to_owned())),
            Seen::Work(BackgroundTasks::None, false),
            Seen::Work(BackgroundTasks::None, true),
            Seen::Work(BackgroundTasks::JustEnded, false),
            Seen::FollowUp(Outcome::Completed, Some(r#"{"word":"tick3"}"#.to_owned())),
        ]
    );
}

#[test]
fn a_task_that_ends_during_the_prompt_s_turn_just_ended() {
    let replay = replayed("background-ended-in-turn");
    assert_eq!(
        seen(&replay.events),
        [
            Seen::Work(BackgroundTasks::Holding, false),
            Seen::Work(BackgroundTasks::JustEnded, false),
            Seen::Turn(Outcome::Completed),
            Seen::Work(BackgroundTasks::None, true),
            Seen::Work(BackgroundTasks::JustEnded, false),
            Seen::FollowUp(Outcome::Completed, Some("DONE".to_owned())),
        ]
    );
}

#[test]
fn an_ambient_task_is_not_counted() {
    let list = edited(&bash().list, |m| m["tasks"][0]["ambient"] = json!(true));
    assert_eq!(feed(&mut prompted(), &[&list]), []);
}

#[test]
fn a_command_with_a_parent_does_not_hold() {
    let list = edited(&bash().list, |m| {
        m["tasks"][0]["parent_task_id"] = json!("a965207c9ca430de7");
    });
    assert_eq!(
        feed(&mut prompted(), &[&list]),
        [Seen::Work(BackgroundTasks::Subagents, false)]
    );
}

#[test]
fn a_command_listed_without_its_parent_after_it_had_one_does_not_hold() {
    let bash = bash();
    let with_parent = edited(&bash.list, |m| {
        m["tasks"][0]["parent_task_id"] = json!("a965207c9ca430de7");
    });
    assert_eq!(
        feed(&mut prompted(), &[&with_parent, &bash.list]),
        [Seen::Work(BackgroundTasks::Subagents, false)]
    );
}

/// A subagent's hand-backs and notifications, recorded: the turn a hand-back gives (`origin.kind`
/// `peer`) after the list emptied leaves the tasks just ended, and so does the empty turn after
/// it, a `system/init` and an empty result that gives no answer.
#[test]
fn a_hand_back_s_turn_and_an_empty_turn_leave_the_tasks_just_ended() {
    let replay = replayed("background-hand-back");
    assert_eq!(
        seen(&replay.events),
        [
            Seen::Work(BackgroundTasks::Running, false),
            Seen::Turn(Outcome::Completed),
            Seen::Work(BackgroundTasks::Subagents, false),
            Seen::Work(BackgroundTasks::Subagents, true),
            Seen::Work(BackgroundTasks::Subagents, false),
            Seen::FollowUp(Outcome::Completed, Some("PINEAPPLE".to_owned())),
            Seen::Work(BackgroundTasks::Subagents, true),
            Seen::Work(BackgroundTasks::Subagents, false),
            Seen::FollowUp(
                Outcome::Completed,
                Some(r#"{"word":"PINEAPPLE"}"#.to_owned())
            ),
            Seen::Work(BackgroundTasks::Running, false),
            Seen::Work(BackgroundTasks::Subagents, false),
            Seen::Work(BackgroundTasks::Subagents, true),
            Seen::Work(BackgroundTasks::JustEnded, true),
            Seen::Work(BackgroundTasks::Running, true),
            Seen::Work(BackgroundTasks::Running, false),
            Seen::FollowUp(
                Outcome::Completed,
                Some(r#"{"word":"PINEAPPLE"}"#.to_owned())
            ),
            Seen::Work(BackgroundTasks::None, false),
            Seen::Work(BackgroundTasks::None, true),
            Seen::Work(BackgroundTasks::JustEnded, false),
            Seen::FollowUp(Outcome::Completed, Some("PINEAPPLE".to_owned())),
            Seen::Work(BackgroundTasks::None, true),
            Seen::Work(BackgroundTasks::JustEnded, false),
        ]
    );
}

/// A subagent's message between a turn's `system/init` and an empty result is not the turn's:
/// the turn stays empty, and the empty result ends it.
#[test]
fn a_subagent_s_message_leaves_a_turn_empty() {
    let lines = transcript_of("2.1.327", "background-hand-back");
    let init = find_out(&lines, |m| m["subtype"] == "init");
    let subagent = find_out(&lines, |m| {
        m["type"] == "assistant" && m["parent_tool_use_id"].is_string()
    });
    let empty = find_out(&lines, |m| m["type"] == "result" && m["num_turns"] == 0);
    let mut codec = prompted();
    let [list, result] = [
        find_out(&lines, |m| m["subtype"] == "background_tasks_changed"),
        find_out(&lines, |m| m["type"] == "result"),
    ];
    feed(&mut codec, &[&list, &result]);

    let events = feed(&mut codec, &[&init, &subagent, &empty]);

    assert_eq!(
        events,
        [
            Seen::Work(BackgroundTasks::Running, true),
            Seen::Work(BackgroundTasks::Running, false),
        ]
    );
}

/// A message of the main conversation's model in a turn of Claude Code's own, then an empty
/// result, as several notifications answered in one turn end: the empty result ends nothing,
/// and the turn's own result ends it with its answer.
#[test]
fn an_empty_result_after_a_message_of_the_turn_ends_nothing() {
    let lines = transcript_of("2.1.327", "background-hand-back");
    let init = find_out(&lines, |m| m["subtype"] == "init");
    let message = find_out(&lines, |m| {
        m["type"] == "assistant" && m["parent_tool_use_id"].is_null()
    });
    let empty = find_out(&lines, |m| m["type"] == "result" && m["num_turns"] == 0);
    let ended = find_out(&lines, |m| {
        m["type"] == "result" && m["origin"]["kind"] == "task-notification" && m["num_turns"] != 0
    });
    let mut codec = prompted();
    let [list, result] = [
        find_out(&lines, |m| m["subtype"] == "background_tasks_changed"),
        find_out(&lines, |m| m["type"] == "result"),
    ];
    feed(&mut codec, &[&list, &result, &init, &message]);

    let at_empty = feed(&mut codec, &[&empty]);
    let at_end = feed(&mut codec, &[&ended]);

    assert_eq!(at_empty, [], "the turn goes on");
    assert_eq!(
        at_end,
        [
            Seen::Work(BackgroundTasks::Running, false),
            Seen::FollowUp(
                Outcome::Completed,
                Some(r#"{"word":"PINEAPPLE"}"#.to_owned())
            ),
        ]
    );
}

/// An empty notification result's own total is not a turn's cost: the next turn's cost is its
/// part of the process's total since the turn before.
#[test]
fn an_empty_notification_result_takes_no_part_of_the_cost() {
    let bash = bash();
    let empty = edited(&bash.follow_up, |m| {
        m["num_turns"] = json!(0);
        m["result"] = json!("");
        m["total_cost_usd"] = json!(0.2);
    });
    let mut codec = prompted();
    let mut events = Vec::new();
    for line in [
        &bash.list,
        &bash.result,
        &bash.init,
        &empty,
        &bash.init,
        &bash.follow_up,
    ] {
        events.extend(receive(&mut codec, line));
    }
    let cost = events
        .iter()
        .find_map(|event| match event {
            CodecEvent::FollowUpEnded(end) => end.usage.cost_usd,
            _ => None,
        })
        .expect("the follow-up's cost");
    assert!((cost - 0.032_180_4).abs() < 1e-9, "not {cost}");
}

/// A denial reported during the prompt's turn, then a turn Claude Code takes by itself while
/// the prompt waits, then the prompt's result repeating the denial: one call, one denial.
#[test]
fn a_denial_repeated_after_a_follow_up_during_the_prompt_s_turn_counts_once() {
    let bash = bash();
    let denied = json!({
        "type": "system",
        "subtype": "permission_denied",
        "tool_name": "Bash",
        "tool_use_id": "toolu_1",
    })
    .to_string();
    let result = edited(&bash.result, |m| {
        m["permission_denials"] = json!([{"tool_name": "Bash", "tool_use_id": "toolu_1"}]);
    });
    let mut codec = prompted();
    let mut events = Vec::new();
    for line in [&denied, &bash.follow_up, &result] {
        events.extend(receive(&mut codec, line));
    }
    let denials: Vec<&CodecEvent> = events
        .iter()
        .filter(|event| matches!(event, CodecEvent::PermissionDenied { .. }))
        .collect();
    assert_eq!(
        denials,
        [&CodecEvent::PermissionDenied {
            tool: "Bash".to_owned(),
            call: "toolu_1".to_owned(),
        }]
    );
}

/// A task ends during the prompt's turn, and after the prompt's result Claude Code lists only a
/// task of its own: the task still just ended, so the settle, not the limit, applies.
#[test]
fn an_ambient_list_after_a_task_ended_in_the_turn_keeps_it_just_ended() {
    let bash = bash();
    let emptied = edited(&bash.list, |m| m["tasks"] = json!([]));
    let ambient = edited(&bash.list, |m| m["tasks"][0]["ambient"] = json!(true));
    assert_eq!(
        feed(
            &mut prompted(),
            &[&bash.list, &emptied, &bash.result, &ambient]
        ),
        [
            Seen::Work(BackgroundTasks::Holding, false),
            Seen::Work(BackgroundTasks::JustEnded, false),
            Seen::Turn(Outcome::Completed),
        ]
    );
}

#[test]
fn interrupt_is_refused_while_no_prompt_is_pending() {
    let bash = bash();
    let mut codec = prompted();
    feed(&mut codec, &[&bash.list, &bash.result, &bash.init]);
    let mut io = CodecIo::default();
    assert_eq!(codec.interrupt(&mut io), Err(CodecError::OutOfOrder));
    assert!(io.take_lines().is_empty(), "no line is written");
}

#[test]
fn a_failed_notification_result_with_no_turns_is_reported() {
    let bash = bash();
    let failed = edited(&bash.follow_up, |m| {
        m["subtype"] = json!("error_during_execution");
        m["is_error"] = json!(true);
        m["num_turns"] = json!(0);
        m["result"] = json!("");
    });
    let mut codec = prompted();
    feed(&mut codec, &[&bash.list, &bash.result, &bash.init]);
    assert_eq!(
        feed(&mut codec, &[&failed]),
        [
            Seen::Work(BackgroundTasks::Holding, false),
            Seen::FollowUp(Outcome::Failed, None),
        ]
    );
}

#[test]
fn a_result_naming_the_prompt_with_a_notification_origin_ends_the_prompt_s_turn() {
    let bash = bash();
    let result = edited(&bash.result, |m| {
        m["origin"] = json!({"kind": "task-notification"});
    });
    let events = receive(&mut prompted(), &result);
    assert_eq!(seen(&events), [Seen::Turn(Outcome::Completed)]);
    assert_eq!(turn_ends(&events)[0].submission, Some(submission(PROMPT)));
}

#[test]
fn a_notification_result_naming_nothing_while_the_prompt_waits_is_a_follow_up() {
    let bash = bash();
    let mut codec = prompted();
    assert_eq!(
        feed(&mut codec, &[&bash.follow_up, &bash.result]),
        [
            Seen::FollowUp(
                Outcome::Completed,
                Some(r#"{"word":"PINEAPPLE"}"#.to_owned())
            ),
            Seen::Turn(Outcome::Completed),
        ]
    );
}

/// A resume whose previous run left background commands running: Claude Code first answers its
/// notice about the orphaned tasks (`__orphan_summary__:shell`) with "No response requested.",
/// then takes the prompt, and the notification's result, naming nothing and with an empty
/// answer, arrives after the prompt's first tool call. It ends no turn of the prompt's, whether
/// it is a turn (reported as Claude Code's own) or an empty placeholder (skipped).
#[test]
fn an_orphan_notice_s_result_during_the_prompt_s_turn_is_not_the_prompt_s() {
    let lines = transcript_of("2.1.327", "background-bash");
    let bash = bash();
    let no_response = edited(
        &find_out(&lines, |m| {
            m["type"] == "assistant" && m["message"]["content"][0]["type"] == "text"
        }),
        |m| m["message"]["content"][0]["text"] = json!("No response requested."),
    );
    let tool_call = find_out(&lines, |m| m["message"]["content"][0]["name"] == "Bash");
    for (name, num_turns, expected) in [
        (
            "a turn",
            1,
            vec![
                Seen::FollowUp(Outcome::Completed, Some(String::new())),
                Seen::Turn(Outcome::Completed),
            ],
        ),
        ("a placeholder", 0, vec![Seen::Turn(Outcome::Completed)]),
    ] {
        let notice = edited(&bash.follow_up, |m| {
            m["num_turns"] = json!(num_turns);
            m["result"] = json!("");
            m.as_object_mut()
                .expect("an object")
                .remove("structured_output");
        });
        let mut codec = prompted();
        let mut events = Vec::new();
        for line in [&bash.init, &no_response, &tool_call, &notice, &bash.result] {
            events.extend(receive(&mut codec, line));
        }
        assert_eq!(seen(&events), expected, "{name}");
        let prompt = turn_ends(&events)[0];
        assert_eq!(prompt.submission, Some(submission(PROMPT)), "{name}");
        assert_eq!(
            prompt.structured,
            Some(json!({"word": "NONE"})),
            "{name}: the prompt's answer"
        );
    }
}

/// A `system/background_tasks_changed` line listing `count` subagents, the first with the ID
/// `first`.
fn task_list(count: usize, first: &str) -> String {
    let tasks: Vec<Value> = (0..count)
        .map(|n| {
            let id = if n == 0 {
                first.to_owned()
            } else {
                format!("a{n}")
            };
            json!({"task_id": id, "task_type": "local_agent"})
        })
        .collect();
    json!({"type": "system", "subtype": "background_tasks_changed", "tasks": tasks}).to_string()
}

/// The list is read under a bound in total: at most 1,000 tasks, each field at most 256 bytes.
#[test]
fn a_task_list_past_its_bounds_breaks_the_protocol() {
    let short = "a0".to_owned();
    for (name, line, refused) in [
        ("1,000 tasks", task_list(1000, &short), false),
        ("1,001 tasks", task_list(1001, &short), true),
        ("an ID of 256 bytes", task_list(1, &"x".repeat(256)), false),
        ("an ID of 257 bytes", task_list(1, &"x".repeat(257)), true),
    ] {
        let mut io = CodecIo::default();
        let read = prompted().receive(line.as_bytes(), &mut io);
        assert_eq!(read.is_err(), refused, "{name}: {read:?}");
        if !refused {
            assert_eq!(
                seen(&io.take_events()),
                [Seen::Work(BackgroundTasks::Running, false)],
                "{name}"
            );
        }
    }
}

/// The codec remembers at most 1,000 denied calls of a turn, each ID at most 256 bytes, however
/// many results arrive while the prompt waits: a call past either bound is reported again when
/// the prompt's result repeats it.
#[test]
fn denied_calls_past_the_codec_s_bounds_are_not_remembered() {
    let bash = bash();
    let denial = |call: &str| {
        json!({
            "type": "system",
            "subtype": "permission_denied",
            "tool_name": "Bash",
            "tool_use_id": call,
        })
        .to_string()
    };
    let many: Vec<String> = (0..=1000).map(|n| format!("toolu_{n}")).collect();
    let long = "t".repeat(257);
    for (name, calls, repeated) in [
        ("the 1,001st call", many, "toolu_1000".to_owned()),
        (
            "an ID of 257 bytes",
            vec!["toolu_0".to_owned(), long.clone()],
            long,
        ),
    ] {
        let mut codec = prompted();
        for call in &calls {
            receive(&mut codec, &denial(call));
        }
        let result = edited(&bash.result, |m| {
            m["permission_denials"] = json!([
                {"tool_name": "Bash", "tool_use_id": calls[0]},
                {"tool_name": "Bash", "tool_use_id": repeated},
            ]);
        });
        let again: Vec<String> = receive(&mut codec, &result)
            .into_iter()
            .filter_map(|event| match event {
                CodecEvent::PermissionDenied { call, .. } => Some(call),
                _ => None,
            })
            .collect();
        assert_eq!(again, [repeated], "{name}");
    }
}

/// The denied calls a turn of Claude Code's own remembers are forgotten when it ends while no
/// prompt waits: after a follow-up that denied 1,000 calls, the next follow-up's result repeating
/// its own denied call still counts it once.
#[test]
fn a_follow_up_s_remembered_calls_end_with_it() {
    let bash = bash();
    let denial = |call: &str| {
        json!({
            "type": "system",
            "subtype": "permission_denied",
            "tool_name": "Bash",
            "tool_use_id": call,
        })
        .to_string()
    };
    let mut codec = prompted();
    feed(&mut codec, &[&bash.list, &bash.result, &bash.init]);
    for n in 0..1000 {
        receive(&mut codec, &denial(&format!("toolu_{n}")));
    }
    feed(&mut codec, &[&bash.follow_up, &bash.init]);
    let again = edited(&bash.follow_up, |m| {
        m["permission_denials"] = json!([{"tool_name": "Bash", "tool_use_id": "toolu_next"}]);
    });

    let events: Vec<CodecEvent> = [denial("toolu_next"), again]
        .iter()
        .flat_map(|line| receive(&mut codec, line))
        .collect();

    let denied: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            CodecEvent::PermissionDenied { call, .. } => Some(call.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(denied, ["toolu_next"]);
}

/// A list whose `tasks` is not a list is refused, and the reason names the list's bound.
#[test]
fn a_task_list_that_is_not_a_list_names_its_bound() {
    let line = json!({"type": "system", "subtype": "background_tasks_changed", "tasks": "none"});

    let read = prompted().receive(line.to_string().as_bytes(), &mut CodecIo::default());

    let reason = read.expect_err("refused").reason;
    assert!(
        reason.contains("expected a list of at most 1000 background tasks"),
        "{reason}"
    );
}

/// A task list cut off before its end is refused by the scan of its type, so it never reaches
/// the tagged parse of the other messages, which would buffer it past the list's bound; the
/// subtype is read only on a `system` line, so another line's subtype of any shape reads as
/// before.
#[test]
fn a_line_is_refused_by_the_scan_of_its_type() {
    let cut_off =
        r#"{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"a"},"#;
    let numeric_subtype = r#"{"type":"assistant","subtype":5,"message":{"content":[]}}"#;
    for (name, line, refusal) in [
        (
            "a task list cut off",
            cut_off,
            Some("a line is not JSON with a string `type`"),
        ),
        (
            "an assistant line with a numeric subtype",
            numeric_subtype,
            None,
        ),
    ] {
        let read = prompted().receive(line.as_bytes(), &mut CodecIo::default());
        let reason = read.err().map(|error| error.reason);
        assert_eq!(
            reason
                .as_deref()
                .map(|reason| reason.split(':').next().unwrap_or(reason)),
            refusal,
            "{name}: {reason:?}"
        );
    }
}
