use super::*;

#[test]
fn migrates_local_agent_and_preserves_unrelated_settings() {
    let mut doc: DocumentMut = "role = 'agent'
[storage]
# Relative to this file.
state_dir = '../state'
config_dir = '../config'
bin_dir = '../bin'
[upstream]
enabled = false
agent_id = 'node-a'
name = 'Node A'
[web]
enabled = false
[local_ipc]
endpoint = '../ipc.sock'
[limits]
upload_bytes = 4294967296
ipc_connections = 12
"
    .parse()
    .unwrap();
    assert!(normalize_manager_fields(&mut doc).unwrap());
    assert_eq!(doc["agent"]["id"].as_str(), Some("node-a"));
    assert_eq!(doc["local_ipc"]["endpoint"].as_str(), Some("../ipc.sock"));
    assert_eq!(doc["limits"]["ipc_connections"].as_integer(), Some(12));
    assert!(!doc["limits"]
        .as_table()
        .unwrap()
        .contains_key("upload_bytes"));
    for key in ["role", "upstream", "web"] {
        assert!(!doc.contains_key(key));
    }
    assert!(doc.to_string().contains("# Relative to this file."));
    assert!(!normalize_manager_fields(&mut doc).unwrap());
}

#[test]
fn retired_fields_in_inline_and_dotted_tables_are_removed() {
    for text in [
        "agent = {id='n', name='Node'}\nlimits = {upload_bytes=1}",
        "agent.id='n'\nagent.name='Node'\nlimits.upload_bytes=1",
        "role='agent'\nagent={id='n',name='Node'}\nupstream={enabled=false,agent_id='n',name='Node'}",
    ] {
        let mut doc = text.parse().unwrap();
        assert!(normalize_manager_fields(&mut doc).unwrap());
        let encoded = doc.to_string();
        assert!(!encoded.contains("upload_bytes") && !encoded.contains("name"));
        assert_eq!(encoded.parse::<toml::Table>().unwrap()["agent"]["id"].as_str(), Some("n"));
    }
}

#[test]
fn refuses_remote_unknown_conflicting_or_invalid_input_without_edits() {
    for text in [
        "role='controller'",
        "role='agent'\nupstream={agent_id='n',enabled=true}",
        "role='agent'\nweb={enabled=true}",
        "role='agent'\nupstream={enabled=false,agent_id='n',controller_url='private'}",
        "role='agent'\nweb={enabled=false,credentials_file='private'}",
        "role='agent'\nupstream.agent_id='x'\nagent.id='y'",
        "role='agent'\nupstream={agent_id='n',name='x'}\nagent.name='y'",
        "agent.name=42",
        "agent.typo=true",
        "limits.upload_bytes=0",
        "limits.upload_bytes=4294967297",
        "limits.upload_bytes='4294967296'",
    ] {
        let mut doc = text.parse::<DocumentMut>().unwrap();
        let before = doc.to_string();
        let err = normalize_manager_fields(&mut doc).unwrap_err();
        assert!(!err.to_string().contains("private"));
        assert_eq!(doc.to_string(), before);
    }
}
