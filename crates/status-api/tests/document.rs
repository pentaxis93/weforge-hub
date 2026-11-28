//! The status document as the contract states it: every kind and state
//! round-trips, a reader ignores members it does not know, the times are
//! written in UTC to the second, and a releases document carries its
//! `releases` member while a Pages document writes none.

use serde_json::{Value, json};
use time::macros::datetime;
use weforge_status_api::{
    Document, File, Held, Kind, Name, Releases, SCHEMA_VERSION, State, Version,
};

const RID: &str = "rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr";
const TIP: &str = "8fa0b0e5b1f3c0d4e6a7b8c9d0e1f2a3b4c5d6e7";

fn fixture() -> String {
    read_fixture("document.json")
}

fn releases_fixture() -> String {
    read_fixture("releases.json")
}

fn read_fixture(name: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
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
        releases: None,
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

#[test]
fn a_releases_document_round_trips() {
    let read: Document = serde_json::from_str(&releases_fixture()).expect("releases fixture");
    assert!(read.names.is_empty());
    assert_eq!(
        read.notes,
        [
            "release 4e4b162c26be946bd7732ede961d88d7d03a902a: its tag refs/tags/v0.3.0 is not canonical"
        ]
    );
    let releases = read.releases.clone().expect("releases member");
    assert_eq!(releases.latest.as_deref(), Some("0.1.0"));
    assert_eq!(
        releases.held,
        [Held {
            version: "0.2.0".to_owned(),
            reason: "linux-arm64 is pending".to_owned(),
        }]
    );
    assert_eq!(releases.bytes, 12_584_330);
    assert_eq!(releases.quota_bytes, 1024 * 1024 * 1024);
    assert_eq!(releases.file_quota_bytes, 256 * 1024 * 1024);
    assert_eq!(releases.versions.len(), 3);
    let candidate = &releases.versions[1];
    assert_eq!(
        *candidate,
        Version {
            version: "0.2.0-rc.1".to_owned(),
            candidate: true,
            tag: "3382932fe664e5e70f226d0f3cc6757638f9847d".to_owned(),
            refs: vec![
                "refs/tags/v0.2.0-rc.1".to_owned(),
                "refs/tags/releases/0.2.0-rc.1".to_owned(),
            ],
            commit: "ba61dd761c5c281bad4a7301eadb63f1d53643f9".to_owned(),
            files: vec![File {
                name: "notes.txt".to_owned(),
                cid: "bafkr4ihdsu4op4t2pp2xttm3qwqqhqhqxbvwbn4iknbjku4nama2tro44y".to_owned(),
                size: None,
                state: State::Skipped,
                reason: Some("the record states no size for notes.txt".to_owned()),
            }],
        }
    );
    let served = &releases.versions[0].files[1];
    assert_eq!(served.size, Some(6_291_456));
    assert_eq!(served.state, State::Serving);
    assert_eq!(served.reason, None);

    let text = serde_json::to_string(&read).expect("serialize");
    assert_eq!(
        serde_json::from_str::<Document>(&text).expect("reread"),
        read
    );

    let mut unset = read;
    let releases = unset.releases.as_mut().expect("releases member");
    releases.latest = None;
    releases.versions[0].files[1].size = None;
    let value = serde_json::to_value(&unset).expect("serialize");
    assert_eq!(value["releases"]["latest"], Value::Null);
    assert_eq!(
        value["releases"]["versions"][0]["files"][1]["size"],
        Value::Null
    );
    assert_eq!(
        serde_json::from_value::<Document>(value).expect("reread"),
        unset
    );
}

#[test]
fn a_releases_document_writes_its_members_in_the_contracts_order() {
    let document = Document {
        names: Vec::new(),
        releases: Some(Releases {
            latest: None,
            held: vec![Held {
                version: "0.1.0".to_owned(),
                reason: "version is pending".to_owned(),
            }],
            bytes: 0,
            quota_bytes: 1,
            file_quota_bytes: 1,
            versions: vec![Version {
                version: "0.1.0".to_owned(),
                candidate: false,
                tag: "ef68b39be83b1314a52ad11d9f6d1d4c91967239".to_owned(),
                refs: vec!["refs/tags/v0.1.0".to_owned()],
                commit: "ec0b4f0b5c90ed0fa911a2972ccc452641b31563".to_owned(),
                files: vec![File {
                    name: "version".to_owned(),
                    cid: "bafkr4igrb7nb3kdu2zxoxnrob5hpgkdiuzg27mga2ydqsyg5mxwgoucr74".to_owned(),
                    size: None,
                    state: State::Pending,
                    reason: None,
                }],
            }],
        }),
        ..document(Vec::new())
    };
    let text = serde_json::to_string(&document).expect("serialize");
    let members = [
        "schema_version",
        "rid",
        "run",
        "stale_after",
        "declared",
        "names",
        "notes",
        "releases",
        "latest",
        "held",
        "bytes",
        "quota_bytes",
        "file_quota_bytes",
        "versions",
    ]
    .map(|member| text.find(&format!("\"{member}\":")).expect(member));
    assert!(members.is_sorted(), "{text}");
    assert!(
        text.contains(concat!(
            r#"{"version":"0.1.0","candidate":false,"#,
            r#""tag":"ef68b39be83b1314a52ad11d9f6d1d4c91967239","#,
            r#""refs":["refs/tags/v0.1.0"],"#,
            r#""commit":"ec0b4f0b5c90ed0fa911a2972ccc452641b31563","#,
            r#""files":[{"name":"version","#,
            r#""cid":"bafkr4igrb7nb3kdu2zxoxnrob5hpgkdiuzg27mga2ydqsyg5mxwgoucr74","#,
            r#""size":null,"state":"pending","reason":null}]}"#,
        )),
        "{text}"
    );
}

#[test]
fn a_pages_document_writes_no_releases_member() {
    let value = serde_json::to_value(document(Vec::new())).expect("serialize");
    assert!(value.get("releases").is_none(), "{value}");
    let contract: Document = serde_json::from_str(&fixture()).expect("fixture");
    let text = serde_json::to_string(&contract).expect("serialize");
    assert!(!text.contains("releases"), "{text}");
}

#[test]
fn a_document_without_releases_reads() {
    let read: Document = serde_json::from_str(&fixture()).expect("fixture");
    assert_eq!(read.releases, None);
}

#[test]
fn a_releases_file_state_is_the_contracts() {
    let read = |state: &str| {
        let mut value: Value = serde_json::from_str(&releases_fixture()).expect("fixture JSON");
        value["releases"]["versions"][0]["files"][0]["state"] = json!(state);
        serde_json::from_value::<Document>(value)
    };
    for state in ["serving", "pending", "skipped", "failed", "kept"] {
        assert!(read(state).is_ok(), "{state}");
    }
    for state in ["withdrawn", "Serving"] {
        assert!(read(state).is_err(), "{state}");
    }
}

#[test]
fn a_missing_releases_member_is_refused() {
    let without = |pointer: &str, member: &str| {
        let mut value: Value = serde_json::from_str(&releases_fixture()).expect("fixture JSON");
        value
            .pointer_mut(pointer)
            .and_then(Value::as_object_mut)
            .unwrap_or_else(|| panic!("{pointer}"))
            .remove(member)
            .unwrap_or_else(|| panic!("{pointer}/{member}"));
        serde_json::from_value::<Document>(value)
    };
    for member in [
        "latest",
        "held",
        "bytes",
        "quota_bytes",
        "file_quota_bytes",
        "versions",
    ] {
        assert!(without("/releases", member).is_err(), "{member}");
    }
    for member in ["version", "reason"] {
        assert!(without("/releases/held/0", member).is_err(), "{member}");
    }
    for member in ["version", "candidate", "tag", "refs", "commit", "files"] {
        assert!(without("/releases/versions/0", member).is_err(), "{member}");
    }
    for member in ["name", "cid", "size", "state", "reason"] {
        assert!(
            without("/releases/versions/0/files/0", member).is_err(),
            "{member}"
        );
    }
}

#[test]
fn the_contracts_examples_are_the_fixtures() {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/service-status.md");
    let contract = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    for example in [fixture(), releases_fixture()] {
        assert!(
            contract.contains(&format!("```json\n{example}```\n")),
            "{example}"
        );
    }
}
