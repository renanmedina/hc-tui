use super::tests::*;
use super::*;
use crate::testcore;
use serde_json::json;

async fn machine_call(method: &'static str, op: MachineOp, expected: serde_json::Value) {
    let expects_connected = matches!(op, MachineOp::Connect { .. } | MachineOp::Block { .. });
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, &[method]).await;
        let req = core.read_request().await;
        assert_eq!(req["method"], method);
        assert_eq!(req["params"], expected);
        core.reply(&req["id"], json!({})).await;
    });
    store.submit(request(Action::Machine(op))).unwrap();
    let out = tokio::time::timeout(testcore::DEADLINE, store.results.recv())
        .await
        .unwrap()
        .unwrap()
        .result;
    if expects_connected {
        assert!(matches!(
            out.unwrap(),
            Outcome::MachineConnected { ref core } if core == "core-fake-1"
        ));
    } else {
        assert!(matches!(out.unwrap(), Outcome::Done));
    }
    server.await.unwrap();
}

#[tokio::test]
async fn machine_add_dispatches_machine_add_with_the_target() {
    machine_call(
        "machine.add",
        MachineOp::Add {
            target: "alice@host-b".into(),
        },
        json!({"target": "alice@host-b"}),
    )
    .await;
}

#[tokio::test]
async fn machine_connect_dispatches_machine_connect_with_the_name() {
    machine_call(
        "machine.connect",
        MachineOp::Connect {
            machine: "host-b".into(),
        },
        json!({"machine": "host-b"}),
    )
    .await;
}

#[tokio::test]
async fn machine_rename_dispatches_machine_rename_with_the_new_name() {
    machine_call(
        "machine.rename",
        MachineOp::Rename {
            machine: "host-b".into(),
            new_name: "build-box".into(),
        },
        json!({"machine": "host-b", "new_name": "build-box"}),
    )
    .await;
}

#[tokio::test]
async fn machine_remove_dispatches_machine_rm_with_the_name() {
    machine_call(
        "machine.rm",
        MachineOp::Remove {
            machine: "host-b".into(),
            ssh_only: false,
        },
        json!({"machine": "host-b"}),
    )
    .await;
}

#[tokio::test]
async fn machine_remove_ssh_only_passes_flag() {
    machine_call(
        "machine.rm",
        MachineOp::Remove {
            machine: "host-b".into(),
            ssh_only: true,
        },
        json!({"machine": "host-b", "ssh_only": true}),
    )
    .await;
}

#[tokio::test]
async fn machine_block_and_unblock_dispatch_machine_block() {
    machine_call(
        "machine.block",
        MachineOp::Block {
            machine: "peer-1".into(),
            off: false,
        },
        json!({"machine": "peer-1"}),
    )
    .await;
    machine_call(
        "machine.block",
        MachineOp::Block {
            machine: "peer-1".into(),
            off: true,
        },
        json!({"machine": "peer-1", "off": true}),
    )
    .await;
}

#[tokio::test]
async fn network_status_action_decodes_result() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, &[hc_proto::method::NETWORK_STATUS]).await;
        let req = core.read_request().await;
        assert_eq!(req["method"], "network.status");
        assert_eq!(req["params"], json!({}));
        core.reply(
            &req["id"],
            json!({
                "joined": true,
                "mode": "cloud",
                "own_name": "workstation",
                "admin": true,
                "relay_state": "ok",
                "sync_state": "ready",
                "members": [],
                "blocked": [],
                "shadowed": []
            }),
        )
        .await;
    });
    store.submit(request(Action::NetworkStatus)).unwrap();
    let out = tokio::time::timeout(testcore::DEADLINE, store.results.recv())
        .await
        .unwrap()
        .unwrap()
        .result
        .unwrap();
    match out {
        Outcome::NetworkStatus { core, status } => {
            assert_eq!(core, "core-fake-1");
            assert!(status.joined);
            assert!(status.admin);
            assert_eq!(status.own_name.as_deref(), Some("workstation"));
        }
        _ => panic!("expected Outcome::NetworkStatus"),
    }
    server.await.unwrap();
}
