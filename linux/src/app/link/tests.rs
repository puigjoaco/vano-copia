use super::*;
use tokio::sync::{mpsc, watch};

#[tokio::test]
async fn cancelling_wait_cannot_dismiss_a_commit_in_either_order() {
    for result in [
        Phase::Done(Names {
            viewer: "MSI".into(),
            host: "MSI".into(),
        }),
        Phase::Failed(Error::Partial(String::new())),
    ] {
        for cancel_first in [true, false] {
            let (tx, states) = watch::channel(Phase::Waiting);
            let (actions, mut rx) = mpsc::channel(1);
            let mut link = Link {
                active: Some(Pairing { states, actions }),
                ..Default::default()
            };
            link.view.change(Phase::Waiting);
            let serial = link.view.serial;
            let phase = if cancel_first {
                let commit = async {
                    assert!(matches!(rx.recv().await, Some(Action::Cancel)));
                    tx.send_replace(result.clone());
                };
                tokio::join!(link.stop(), commit).0
            } else {
                tx.send_replace(result.clone());
                link.next().await
            };
            assert_eq!(phase, result);
            link.view.change(phase);
            assert!(!link.view.accepts(serial));
            assert!(link.view.accepts(link.view.serial));
        }
    }
}
