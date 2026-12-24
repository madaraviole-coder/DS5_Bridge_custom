use napi::bindgen_prelude::Promise;
use napi::threadsafe_function::{
    ErrorStrategy, ThreadSafeCallContext, ThreadsafeFunction, ThreadsafeFunctionCallMode,
};
use napi::{Error, JsFunction, Status};
use serde_json::{json, Value};
use tokio::sync::oneshot;

pub(super) struct Host(ThreadsafeFunction<String, ErrorStrategy::Fatal>);

#[derive(Debug)]
pub(super) struct HostError {
    pub message: String,
    pub safe: bool,
}

impl HostError {
    pub fn public(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            safe: true,
        }
    }

    pub fn internal() -> Self {
        Self {
            message: "The companion host could not complete the operation.".into(),
            safe: false,
        }
    }

    pub fn sanitize(self, fallback: &str) -> Self {
        if self.safe {
            self
        } else {
            Self::public(fallback)
        }
    }
}

impl From<HostError> for Error {
    fn from(error: HostError) -> Self {
        Self::from_reason(error.message)
    }
}

impl Host {
    pub fn new(callback: JsFunction) -> napi::Result<Self> {
        callback
            .create_threadsafe_function(0, |context: ThreadSafeCallContext<String>| {
                Ok(vec![context.env.create_string(&context.value)?])
            })
            .map(Self)
    }

    pub async fn call(&self, operation: &str, input: Value) -> Result<Value, HostError> {
        let (send, receive) = oneshot::channel();
        let request = json!({"operation": operation, "input": input}).to_string();
        let status = self.0.call_with_return_value(
            request,
            ThreadsafeFunctionCallMode::NonBlocking,
            |promise: Promise<String>| {
                let _ = send.send(promise);
                Ok(())
            },
        );
        if status != Status::Ok {
            return Err(HostError::internal());
        }
        let result = receive
            .await
            .map_err(|_| HostError::internal())?
            .await
            .map_err(|_| HostError::internal())?;
        let mut envelope: Value =
            serde_json::from_str(&result).map_err(|_| HostError::internal())?;
        if envelope["ok"] == true {
            return Ok(std::mem::take(&mut envelope["value"]));
        }
        Err(HostError {
            message: envelope["message"]
                .as_str()
                .unwrap_or("The companion host could not complete the operation.")
                .to_owned(),
            safe: envelope["safe"] == true,
        })
    }

    pub async fn now(&self) -> Result<u64, HostError> {
        self.call("now", Value::Null)
            .await?
            .as_u64()
            .ok_or_else(HostError::internal)
    }

    pub async fn delay(&self, milliseconds: u64) -> Result<(), HostError> {
        self.call("delay", json!(milliseconds)).await?;
        Ok(())
    }
}
