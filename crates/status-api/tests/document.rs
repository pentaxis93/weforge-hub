//! The status document as the contract states it: every kind and state
//! round-trips, a reader ignores members it does not know, and the times
//! are written in UTC to the second.

use serde_json::{Value, json};
use time::macros::datetime;
use weforge_status_api::{Document, Kind, Name, SCHEMA_VERSION, State};

const RID: &str = "rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr";
const TIP: &str = "8fa0b0e5b1f3c0d4e6a7b8c9d0e1f2a3b4c5d6e7";

fn fixture() -> String {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/document.json");
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

fn document(names: Vec<Name>) -> Document {
    Document {
        schema_version: SCHEMA_VERSION,
        rid: RID.to_owned(),
        run: datetime!(2026-10-30 18:20:11 UTC),
        stale_after: datetime!(2026-10-30 18:30:11 UTC),
        declared: true,
        names,
        notes: vec!["no canonical pages branch; its sites are kept".to_owned()],
    }
}

#[test]
fn every_kind_and_state_round_trips() {
    let kinds = [
        (Kind::Derived, "derived"),
        (Kind::Label, "label"),
        (Kind::Domain, "domain"),
    ];
    let states = [
        (State::Serving, "serving"),
        (State::Pending, "pending"),
        (State::Skipped, "skipped"),
        (State::Kept, "kept"),
        (State::Failed, "failed"),
    ];
    let mut names = Vec::new();
    for (kind, kind_text) in kinds {
        for (state, state_text) in states {
            let name = Name {
                name: format!("{kind_text}-{state_text}.example"),
                kind,
                state,
                tip: (state == State::Serving).then(|| TIP.to_owned()),
                reason: (state != State::Serving).then(|| format!("{state_text} because")),
            };
            let value = serde_json::to_value(&name).expect("serialize");
            assert_eq!(value["kind"], kind_text);
            assert_eq!(value["state"], state_text);
            assert_eq!(serde_json::from_value::<Name>(value).expect("read"), name);
            names.push(name);
        }
    }
    let written = document(names);
    let text = serde_json::to_string(&written).expect("serialize");
    assert_eq!(
        serde_json::from_str::<Document>(&text).expect("read"),
        written
    );
}

#[test]
fn the_members_are_written_in_the_contracts_order_with_nulls() {
    let text = serde_json::to_string(&document(vec![Name {
        name: "docs.weforge.page".to_owned(),
        kind: Kind::Label,
        state: State::Pending,
        tip: None,
        reason: None,
    }]))
    .expect("serialize");
    let members = [
        "schema_version",
        "rid",
        "run",
        "stale_after",
        "declared",
        "names",
        "notes",
    ]
    .map(|member| text.find(&format!("\"{member}\":")).expect(member));
    assert!(members.is_sorted(), "{text}");
    assert!(
        text.contains(
            r#"{"name":"docs.weforge.page","kind":"label","state":"pending","tip":null,"reason":null}"#
        ),
        "{text}"
    );
}

#[test]
fn an_unknown_member_is_ignored() {
    let plain: Document = serde_json::from_str(&fixture()).expect("fixture");
    let mut extended: Value = serde_json::from_str(&fixture()).expect("fixture JSON");
    extended["services_seen"] = json!(["pages"]);
    extended["names"][1]["since"] = json!("2026-10-29T00:00:00Z");
    assert_eq!(
        serde_json::from_value::<Document>(extended).expect("extended"),
        plain
    );
}

#[test]
fn a_missing_member_is_refused() {
    for member in [
        "schema_version",
        "rid",
        "run",
        "stale_after",
        "declared",
        "names",
        "notes",
    ] {
        let mut value: Value = serde_json::from_str(&fixture()).expect("fixture JSON");
        value.as_object_mut().expect("object").remove(member);
        assert!(
            serde_json::from_value::<Document>(value).is_err(),
            "{member}"
        );
    }
    let mut value: Value = serde_json::from_str(&fixture()).expect("fixture JSON");
    value["names"][0]
        .as_object_mut()
        .expect("name")
        .remove("tip");
    assert!(serde_json::from_value::<Document>(value).is_err());
}

#[test]
fn an_unknown_kind_or_state_is_refused() {
    for (member, value) in [("kind", "alias"), ("state", "Serving")] {
        let mut document: Value = serde_json::from_str(&fixture()).expect("fixture JSON");
        document["names"][0][member] = json!(value);
        assert!(
            serde_json::from_value::<Document>(document).is_err(),
            "{member}"
        );
    }
}

#[test]
fn times_are_written_in_utc_to_the_second() {
    let mut written = document(Vec::new());
    written.run = datetime!(2026-10-30 20:20:11.123_456_789 +02:00);
    written.stale_after = datetime!(2026-10-30 18:30:11.5 UTC);
    let value = serde_json::to_value(&written).expect("serialize");
    assert_eq!(value["run"], "2026-10-30T18:20:11Z");
    assert_eq!(value["stale_after"], "2026-10-30T18:30:11Z");
}

#[test]
fn a_reader_accepts_any_rfc3339_time() {
    let mut value: Value = serde_json::from_str(&fixture()).expect("fixture JSON");
    value["run"] = json!("2026-10-30T20:20:11.25+02:00");
    let read: Document = serde_json::from_value(value).expect("read");
    assert_eq!(read.run, datetime!(2026-10-30 18:20:11.25 UTC));
    let mut value: Value = serde_json::from_str(&fixture()).expect("fixture JSON");
    value["run"] = json!("yesterday");
    assert!(serde_json::from_value::<Document>(value).is_err());
}

#[test]
fn the_contract_example_reads() {
    let read: Document = serde_json::from_str(&fixture()).expect("fixture");
    assert_eq!(read.schema_version, SCHEMA_VERSION);
    assert_eq!(read.rid, RID);
    assert_eq!(read.stale_after - read.run, time::Duration::minutes(10));
    assert!(read.declared);
    assert_eq!(
        read.names[1],
        Name {
            name: "docs.weforge.page".to_owned(),
            kind: Kind::Label,
            state: State::Skipped,
            tip: None,
            reason: Some("the label docs is held by rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c".to_owned()),
        }
    );
    assert_eq!(read.names[2].tip.as_deref(), Some(TIP));
    assert!(read.notes.is_empty());
}

#[test]
fn a_document_is_named_by_the_full_repository_id() {
    assert_eq!(
        Document::file_name(RID),
        "rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr.json"
    );
}

#[test]
fn a_document_time_carries_into_another_shape() {
    #[derive(serde::Serialize, serde::Deserialize)]
    struct Shape {
        #[serde(with = "weforge_status_api::rfc3339")]
        at: time::OffsetDateTime,
    }
    let text = serde_json::to_string(&Shape {
        at: datetime!(2026-10-30 20:20:11.9 +02:00),
    })
    .expect("serialize");
    assert_eq!(text, r#"{"at":"2026-10-30T18:20:11Z"}"#);
    let read: Shape = serde_json::from_str(&text).expect("read");
    assert_eq!(
        weforge_status_api::rfc3339::format(&read.at),
        "2026-10-30T18:20:11Z"
    );
}
