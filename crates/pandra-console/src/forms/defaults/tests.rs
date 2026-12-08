use pandra_ops::{Answer, ConfigChange, Question, Scope, SetRequest, SetValue};
use pandra_protocol::AddedSource;

use super::{KeyText, Sources};
use crate::forms::{Facts, Form, FormScreen};
use crate::style::Coloring;
use crate::testing::{Sandbox, answer_field, idle, settle};
use crate::widgets::question::{Asked, Reply};

#[test]
fn a_list_of_several_rows_reads_every_checked_row() {
    // Each row: its name, the rows checked, the list the save writes, and the answered line.
    let rows = [
        ("two", vec![0, 2], "[\"pandra\", \"repo\"]", "pandra, repo"),
        ("none", Vec::new(), "[]", ""),
    ];
    for (name, checked, list, line) in rows {
        let mut form = Form::new(Sources {
            key: "defaults.instruction-sources".to_owned(),
            question: "instruction-sources".to_owned(),
            offered: &AddedSource::INSTRUCTION,
            current: vec!["home".to_owned()],
            set: true,
        });
        let facts = Facts::default();
        form.answer(&facts, Reply::Answer(Answer::Selected(checked.clone())));
        let set: Vec<SetRequest> = form
            .changes()
            .into_iter()
            .map(|change| match change {
                ConfigChange::Set(set) => set,
                other => panic!("{name}: {other:?}"),
            })
            .collect();
        assert_eq!(
            set,
            [SetRequest {
                scope: Scope::Root,
                key: "defaults.instruction-sources".to_owned(),
                value: SetValue::Text(list.to_owned()),
            }],
            "{name}"
        );
        let answered = format!("{:?}", form.answered(&facts));
        assert!(
            answered.contains(&format!("answer: {line:?}")),
            "{name}: {answered}"
        );
        // Going back to the list, as a refused save does, keeps what it checked.
        form.back();
        let field = form.current(&facts).expect("the list");
        let Asked::Question(Question::Select { checked: kept, .. }) = field.asked else {
            panic!("{name}: a list: {:?}", field.asked);
        };
        assert_eq!(kept, checked, "{name}");
    }
}

#[test]
fn an_unchanged_answer_saves_nothing() {
    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::Off);
    app.push(Box::new(FormScreen::new(
        "preload-skills",
        Form::new(KeyText {
            key: "defaults.preload-skills".to_owned(),
            question: "preload-skills".to_owned(),
            current: "[]".to_owned(),
            set: false,
        }),
    )));
    settle(&mut app);
    answer_field(&mut app, "");
    idle(&mut app);
    assert!(app.stack.is_empty(), "a pop-up stayed open");
    assert!(
        !sandbox
            .root
            .path()
            .join("config/pandra/config.toml")
            .exists()
    );
}
