//! A prompt admitted after its session was removed fails with `Session.NotFoundError` instead of the `session_inbox`
//! foreign-key failure (`session-remove.test.ts` in 2.6.7, #73163).

use std::sync::Arc;

use oc_core::bus::Bus;
use oc_core::session::{CreateInput, PromptInput, SessionError, Sessions};
use oc_schema::types::LocationRef;

async fn setup() -> (Sessions, tempfile::TempDir) {
    let db = oc_storage::Database::memory().unwrap();
    (Sessions::new(Bus::new(db), "test"), tempfile::tempdir().unwrap())
}

async fn create(sessions: &Sessions, dir: &tempfile::TempDir) -> String {
    sessions
        .create(CreateInput {
            location: Some(LocationRef { directory: dir.path().display().to_string(), workspace_id: None }),
            ..Default::default()
        })
        .await
        .unwrap()
        .id
}

/// The session is removed while the prompt is being prepared, after its lookup and before its admission.
#[tokio::test]
async fn a_prompt_admitted_after_its_session_was_removed_is_not_found() {
    let (sessions, dir) = setup().await;
    let id = create(&sessions, &dir).await;
    let remover = sessions.clone();
    sessions.set_prompt_hook(Arc::new(move |session: String| {
        let remover = remover.clone();
        Box::pin(async move { remover.remove(&session).unwrap() })
    }));
    let result = sessions.prompt(&id, PromptInput { text: "race".into(), ..Default::default() }).await;
    assert!(matches!(&result, Err(SessionError::NotFound(missing)) if *missing == id), "{result:?}");
    assert!(sessions.get(&id).is_err());
}

/// "returns NotFoundError instead of a foreign-key defect when prompt races remove"
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_prompt_racing_remove_succeeds_or_is_not_found() {
    let (sessions, dir) = setup().await;
    for i in 0..10 {
        let id = create(&sessions, &dir).await;
        let (removed, prompted) = tokio::join!(
            async { sessions.remove(&id) },
            sessions.prompt(&id, PromptInput { text: format!("race-{i}"), ..Default::default() }),
        );
        assert!(removed.is_ok(), "{removed:?}");
        if let Err(e) = prompted {
            assert!(matches!(e, SessionError::NotFound(_)), "{e:?}");
        }
    }
}
