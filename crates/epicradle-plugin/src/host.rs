//! The only door from a plugin back into epiCradle.
//!
//! A plugin never touches the file system, the shell or the network itself. It asks a [`Host`],
//! by value (JSON in, JSON out), and the host decides. The runtime's `Host` routes a request
//! through the same authorization, approval and taint path as a model tool call, so a plugin has
//! no way around policy. [`GuardedHost`] adds a second check, in this crate: the request must be
//! covered by what the plugin was granted.

use std::future::Future;
use std::pin::Pin;

use serde_json::Value;

use crate::capability::{Capability, CapabilitySet};
use crate::error::PluginError;

/// A boxed, `Send` future. Plugin traits use this instead of `async fn` so they stay
/// dyn-compatible without a macro crate (the workspace does not use `async_trait` either).
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A request from plugin code to the host. Everything in it is plain data.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct HostRequest {
    /// What authority the request uses. The host refuses a request the plugin was not granted.
    pub capability: Capability,
    /// The operation, for example `"call_tool"`.
    pub operation: String,
    /// Arguments, by value.
    pub arguments: Value,
}

impl HostRequest {
    /// A request using `capability` for `operation` with `arguments`.
    pub fn new(capability: Capability, operation: impl Into<String>, arguments: Value) -> Self {
        Self {
            capability,
            operation: operation.into(),
            arguments,
        }
    }
}

/// The host side of [`HostRequest`]s.
pub trait Host: Send + Sync {
    /// Performs `request` and returns its result by value.
    fn call(&self, request: HostRequest) -> BoxFuture<'_, Result<Value, PluginError>>;
}

/// A host that refuses everything: what a plugin gets when nothing was injected.
#[derive(Debug, Clone, Copy, Default)]
pub struct DenyHost;

impl Host for DenyHost {
    fn call(&self, request: HostRequest) -> BoxFuture<'_, Result<Value, PluginError>> {
        Box::pin(async move {
            Err(PluginError::HostDenied(format!(
                "no host is available for `{}` ({})",
                request.operation, request.capability
            )))
        })
    }
}

/// Wraps a [`Host`] so only requests covered by `granted` get through.
pub struct GuardedHost<'h> {
    inner: &'h dyn Host,
    granted: &'h CapabilitySet,
}

impl<'h> GuardedHost<'h> {
    /// Guards `inner` with `granted`.
    #[must_use]
    pub const fn new(inner: &'h dyn Host, granted: &'h CapabilitySet) -> Self {
        Self { inner, granted }
    }
}

impl Host for GuardedHost<'_> {
    fn call(&self, request: HostRequest) -> BoxFuture<'_, Result<Value, PluginError>> {
        if !self.granted.permits(&request.capability) {
            let message = format!(
                "`{}` needs {} which this plugin was not granted",
                request.operation, request.capability
            );
            return Box::pin(async move { Err(PluginError::HostDenied(message)) });
        }
        self.inner.call(request)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    struct Echo;
    impl Host for Echo {
        fn call(&self, request: HostRequest) -> BoxFuture<'_, Result<Value, PluginError>> {
            Box::pin(async move { Ok(request.arguments) })
        }
    }

    pub(crate) fn block_on<T>(fut: impl Future<Output = T>) -> T {
        use std::task::{Context, Poll, Waker};
        let mut fut = std::pin::pin!(fut);
        let mut cx = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(v) = fut.as_mut().poll(&mut cx) {
                return v;
            }
        }
    }

    #[test]
    fn guarded_host_only_forwards_granted_requests() {
        let granted = CapabilitySet::none().with(Capability::Shell);
        let guarded = GuardedHost::new(&Echo, &granted);
        let ok = block_on(guarded.call(HostRequest::new(Capability::Shell, "run", json!(1))));
        assert_eq!(ok.unwrap(), json!(1));
        let denied = block_on(guarded.call(HostRequest::new(
            Capability::Net {
                hosts: vec!["example.com".into()],
            },
            "get",
            json!(null),
        )));
        assert!(matches!(denied, Err(PluginError::HostDenied(_))));
    }

    #[test]
    fn deny_host_refuses_everything() {
        let out = block_on(DenyHost.call(HostRequest::new(Capability::Shell, "run", json!(null))));
        assert!(matches!(out, Err(PluginError::HostDenied(_))));
    }
}
