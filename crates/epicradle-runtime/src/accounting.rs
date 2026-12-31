//! Bridge the SDK's ordered, bounded admission queue to the session database.
//! A worker owns the SDK receiver so cancellation of a turn cannot cancel settlement.
use epicradle_types::sync::lock;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::kernel::SharedStore;
use connectllm::engine::{
    Client, ClientBuilder,
    accounting::{AttemptEvent, AttemptSink},
};
use epicradle_types::SessionId;
use tokio::sync::{mpsc, oneshot};

use crate::{error::RuntimeError, provider::ProviderCallContext};

const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub(crate) struct Billing {
    pub store: Arc<SharedStore>,
    pub session: SessionId,
    pub ceiling: Option<u64>,
}

struct Call {
    billing: Option<Billing>,
    failed: AtomicBool,
}

type Calls = Arc<Mutex<HashMap<String, Arc<Call>>>>;

#[derive(Clone)]
pub(crate) struct AttemptRouter {
    calls: Calls,
    flush: mpsc::Sender<oneshot::Sender<()>>,
}

pub(crate) struct Registration {
    router: AttemptRouter,
    id: String,
    call: Arc<Call>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        lock(&self.router.calls).remove(&self.id);
    }
}

fn unavailable() -> RuntimeError {
    RuntimeError::Provider("provider accounting unavailable".into())
}

impl AttemptRouter {
    pub fn build(builder: ClientBuilder) -> Result<(Client, Self), RuntimeError> {
        let (sink, mut events) = AttemptSink::channel(256, TIMEOUT);
        let (flush, mut barriers) = mpsc::channel::<oneshot::Sender<()>>(256);
        let calls = Calls::default();
        let registry = calls.clone();
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        std::thread::Builder::new()
            .name("epicradle-accounting".into())
            .spawn(move || {
                // Keep ownership until the terminal receipt even after the caller disappears.
                let mut active = HashMap::new();
                let lookup = |id: &str| lock(&registry).get(id).cloned();
                let mut handle = |event| match event {
                    AttemptEvent::Admit { quote, reply } => {
                        let Some(call) = lookup(&quote.request_id) else {
                            let _ = reply.send(false);
                            return;
                        };
                        let admitted = if call.failed.load(Ordering::Acquire) {
                            false
                        } else if let Some(billing) = &call.billing {
                            billing
                                .store
                                .lock()
                                .reserve_attempt(&billing.session, &quote, billing.ceiling)
                                .unwrap_or_else(|error| {
                                    tracing::error!(%error,"provider reservation failed");
                                    call.failed.store(true, Ordering::Release);
                                    false
                                })
                        } else {
                            true
                        };
                        if admitted {
                            active.insert(quote.attempt_id, call);
                        }
                        let _ = reply.send(admitted);
                    }
                    AttemptEvent::Receipt(receipt) => {
                        if let Some(call) = active
                            .remove(&receipt.quote.attempt_id)
                            .or_else(|| lookup(&receipt.quote.request_id))
                            && let Some(billing) = &call.billing
                            && let Err(error) = billing
                                .store
                                .lock()
                                .record_receipt(&billing.session, &receipt)
                        {
                            tracing::error!(%error,"provider receipt failed");
                            call.failed.store(true, Ordering::Release);
                        }
                    }
                };
                runtime.block_on(async {
                    loop {
                        tokio::select! {
                            Some(event) = events.recv() => handle(event),
                            Some(done) = barriers.recv() => {
                                // SDK terminal events enqueue receipts before returning to the adapter.
                                // Include refusals that had no preceding admission.
                                for _ in 0..events.len() {
                                    if let Ok(event) = events.try_recv() { handle(event); }
                                }
                                let _ = done.send(());
                            }
                            else => break,
                        }
                    }
                });
            })?;
        Ok((
            builder.with_attempt_sink(sink).build(),
            Self { calls, flush },
        ))
    }

    pub fn register(&self, context: &ProviderCallContext) -> Result<Registration, RuntimeError> {
        let id = context.request_id.to_string();
        let call = Arc::new(Call {
            billing: context.billing.clone(),
            failed: AtomicBool::new(false),
        });
        let mut calls = lock(&self.calls);
        if calls.contains_key(&id) {
            return Err(RuntimeError::InvalidInput(
                "duplicate provider request".into(),
            ));
        }
        calls.insert(id.clone(), call.clone());
        Ok(Registration {
            router: self.clone(),
            id,
            call,
        })
    }
}

pub(crate) async fn drain(registration: Option<&Registration>) -> Result<(), RuntimeError> {
    let Some(registration) = registration else {
        return Ok(());
    };
    tokio::time::timeout(TIMEOUT, async {
        let (done, rx) = oneshot::channel();
        registration
            .router
            .flush
            .send(done)
            .await
            .map_err(|_| unavailable())?;
        rx.await.map_err(|_| unavailable())?;
        if registration.call.failed.load(Ordering::Acquire) {
            return Err(unavailable());
        }
        Ok(())
    })
    .await
    .map_err(|_| unavailable())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connectllm_provider::ConnectLlmProvider;
    use crate::provider::{LlmProvider, ProviderDelta, ProviderRequest};
    use connectllm::core::{
        BoxFuture, BoxStream, CallContext, ChatModel, ChatRequest, ChatResponse, FinishReason,
        LlmError, ModelCapabilities, ResponseMeta, StreamEvent, Usage,
    };
    use connectllm::engine::EndpointEntry;
    use epicradle_storage::EventStore;
    use epicradle_types::BlobHash;
    use futures::{StreamExt, stream};
    use std::sync::atomic::AtomicUsize;

    struct Metered(AtomicUsize);

    impl ChatModel for Metered {
        fn capabilities(&self, _: &str) -> Option<ModelCapabilities> {
            None
        }
        fn chat<'a>(
            &'a self,
            _: &'a CallContext,
            _: ChatRequest,
        ) -> BoxFuture<'a, Result<ChatResponse, LlmError>> {
            unreachable!()
        }
        fn chat_stream<'a>(
            &'a self,
            ctx: &'a CallContext,
            req: ChatRequest,
        ) -> BoxFuture<'a, Result<BoxStream<'static, Result<StreamEvent, LlmError>>, LlmError>>
        {
            Box::pin(async move {
                assert!(ctx.allow_retries);
                let start = Ok(StreamEvent::MessageStart {
                    endpoint: "paid".into(),
                    model: req.model,
                    provider_request_id: Some("provider-id".into()),
                });
                match self.0.fetch_add(1, Ordering::SeqCst) {
                    0 => Err(LlmError::RateLimited {
                        message: "retry".into(),
                        retry_after: Some(Duration::from_millis(1)),
                        provenance: Box::default(),
                    }),
                    3 => std::future::pending().await,
                    1 | 4 => {
                        let mut usage = Usage::default();
                        usage.reported = true;
                        usage.output_tokens = 10;
                        usage.cost_microdollars = Some(500);
                        Ok(stream::iter([
                            start,
                            Ok(StreamEvent::MessageEnd {
                                finish_reason: FinishReason::Stop,
                                usage,
                                meta: ResponseMeta::default(),
                            }),
                        ])
                        .boxed())
                    }
                    _ => Ok(stream::iter([start]).chain(stream::pending()).boxed()),
                }
            })
        }
    }

    fn request() -> ProviderRequest {
        ProviderRequest {
            model: "gpt-5.4".into(),
            max_tokens: 100,
            cached_system_prefix: "private instruction".into(),
            cache_affinity_key: None,
            messages: vec![],
            tools: vec![],
            image_blobs: std::collections::BTreeMap::new(),
            response_schema: None,
        }
    }

    fn new_session(store: &mut EventStore) -> SessionId {
        store
            .create_session(
                std::path::Path::new("."),
                "test",
                "model",
                BlobHash::digest(b"test"),
            )
            .unwrap()
            .id
    }

    fn billed(store: &Arc<SharedStore>, session: SessionId, ceiling: u64) -> ProviderCallContext {
        let mut ctx = ProviderCallContext::new(Some(1_000_000));
        ctx.billing = Some(Billing {
            session,
            store: store.clone(),
            ceiling: Some(ceiling),
        });
        ctx
    }

    fn paid_provider(start: usize) -> (ConnectLlmProvider, Arc<Metered>) {
        let model = Arc::new(Metered(AtomicUsize::new(start)));
        let builder = Client::builder()
            .register_endpoint(EndpointEntry::custom("paid", "test").with_chat(model.clone()));
        let provider =
            ConnectLlmProvider::from_builder("paid", "paid", "gpt-5.4", builder).unwrap();
        (provider, model)
    }

    #[tokio::test]
    async fn connectllm_concurrent_sessions_finish_in_reverse_order_before_first_byte() {
        let mut store = EventStore::open_in_memory().unwrap();
        let first = new_session(&mut store);
        let second = new_session(&mut store);
        let store = Arc::new(SharedStore::new(store));
        let (provider, model) = paid_provider(3);
        let a = billed(&store, first, 1_000_000);
        let id = a.request_id;
        let mut opening = provider.stream_with_context(request(), a);
        tokio::time::timeout(TIMEOUT,async{
            tokio::select!{
                _=&mut opening=>panic!("expected pending request"),
                ()=async{while model.0.load(Ordering::SeqCst)==3{tokio::time::sleep(Duration::from_millis(1)).await;}}=>{}
            }
        }).await.unwrap();
        let b = billed(&store, second, 1_000_000);
        let mut complete = provider.stream_with_context(request(), b).await.unwrap();
        while let Some(delta) = complete.next().await {
            delta.unwrap();
        }
        assert_eq!(store.lock().effective_spend(&second).unwrap(), Some(0.0005));
        let held = store.lock().request_charge(&first, id).unwrap().unwrap();
        assert!(held > 0);
        drop(opening);
        wait_for_receipt(&store, first, id, held).await;
        assert_eq!(store.lock().effective_spend(&second).unwrap(), Some(0.0005));
    }

    #[tokio::test]
    async fn connectllm_retries_and_cancelled_streams_keep_separate_receipts() {
        let mut store = EventStore::open_in_memory().unwrap();
        let session = new_session(&mut store);
        let store = Arc::new(SharedStore::new(store));
        let context = |ceiling| billed(&store, session, ceiling);
        let (provider, model) = paid_provider(0);
        let ctx = context(1_000_000);
        let id = ctx.request_id;
        let mut stream = provider.stream_with_context(request(), ctx).await.unwrap();
        let mut done = false;
        while let Some(delta) = stream.next().await {
            done |= matches!(delta.unwrap(), ProviderDelta::Done(_));
        }
        assert!(done);
        {
            let lock = store.lock();
            let rows = lock.provider_attempts(&session, false).unwrap();
            assert_eq!(rows.len(), 2);
            assert!(
                rows.iter()
                    .all(|r| r.revision == 1 && r.request_id == id.to_string())
            );
            assert!(rows.iter().any(|r| r.retained_microdollars == Some(500)));
            assert!(lock.request_charge(&session, id).unwrap().unwrap() > 500);
            assert!(
                !serde_json::to_string(&rows)
                    .unwrap()
                    .contains("private instruction")
            );
        }
        // Simulate a stale caller allowance. The durable cap must still prevent dispatch.
        assert!(
            provider
                .stream_with_context(request(), context(1))
                .await
                .is_err()
        );
        assert_eq!(model.0.load(Ordering::SeqCst), 2);
        assert!(
            store
                .lock()
                .provider_attempts(&session, false)
                .unwrap()
                .iter()
                .any(|r| r.snapshot["measurement"] == "NeverDispatched")
        );

        let ctx = context(1_000_000);
        let id = ctx.request_id;
        let stream = provider.stream_with_context(request(), ctx).await.unwrap();
        let held = store.lock().request_charge(&session, id).unwrap().unwrap();
        assert!(held > 0);
        drop(stream);
        drop(provider);
        wait_for_receipt(&store, session, id, held).await;
    }

    async fn wait_for_receipt(
        store: &SharedStore,
        session: SessionId,
        id: epicradle_types::EventId,
        held: u64,
    ) {
        tokio::time::timeout(TIMEOUT, async {
            loop {
                let rows = store.lock().provider_attempts(&session, true).unwrap();
                if rows.iter().any(|r| {
                    r.revision == 1
                        && r.request_id == id.to_string()
                        && r.retained_microdollars == Some(held)
                }) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }
}
