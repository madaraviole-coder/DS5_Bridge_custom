use crate::mods;
use axum::body::{to_bytes, Body};
use axum::extract::{Request, State};
use axum::http::{header::CONTENT_TYPE, StatusCode};
use axum::response::Response;
use axum::Router;
use napi::bindgen_prelude::AsyncTask;
use napi::threadsafe_function::{
    ErrorStrategy, ThreadSafeCallContext, ThreadsafeFunction, ThreadsafeFunctionCallMode,
};
use napi::{Env, Error, JsFunction, Result, Status, Task};
use napi_derive::napi;
use serde_json::{json, Value};
use std::net::{Ipv4Addr, TcpListener};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::runtime::{Builder, Runtime};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::timeout;

static RUNTIME: OnceLock<std::io::Result<Runtime>> = OnceLock::new();

fn runtime() -> Result<&'static Runtime> {
    RUNTIME
        .get_or_init(|| {
            Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
        })
        .as_ref()
        .map_err(|error| Error::from_reason(error.to_string()))
}

struct ApiState {
    allow_mcp: AtomicBool,
    host: ThreadsafeFunction<String, ErrorStrategy::Fatal>,
}

#[napi]
pub struct ModsListener {
    port: u16,
    state: Arc<ApiState>,
    stop: Option<oneshot::Sender<()>>,
    server: Option<JoinHandle<()>>,
}

#[napi]
impl ModsListener {
    #[napi(constructor)]
    pub fn new(env: Env, port: u16, allow_mcp: bool, host: JsFunction) -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).map_err(Error::from)?;
        listener.set_nonblocking(true).map_err(Error::from)?;
        let port = listener.local_addr().map_err(Error::from)?.port();
        let runtime = runtime()?;
        let mut host =
            host.create_threadsafe_function(0, |context: ThreadSafeCallContext<String>| {
                Ok(vec![context.env.create_string(&context.value)?])
            })?;
        host.unref(&env)?;
        let state = Arc::new(ApiState {
            allow_mcp: AtomicBool::new(allow_mcp),
            host,
        });
        let app = Router::new().fallback(handle).with_state(state.clone());
        let (stop, stopped) = oneshot::channel();
        let listener = {
            let _runtime = runtime.enter();
            tokio::net::TcpListener::from_std(listener).map_err(Error::from)?
        };
        let server = runtime.spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = stopped.await;
                })
                .await;
        });
        Ok(Self {
            port,
            state,
            stop: Some(stop),
            server: Some(server),
        })
    }

    #[napi(getter)]
    pub fn port(&self) -> u16 {
        self.port
    }

    #[napi]
    pub fn allow_mcp(&self, allow: bool) {
        self.state.allow_mcp.store(allow, Ordering::Relaxed);
    }

    #[napi]
    pub fn close(&mut self) -> AsyncTask<StopModsListener> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        AsyncTask::new(StopModsListener(self.server.take()))
    }
}

impl Drop for ModsListener {
    fn drop(&mut self) {
        if let Some(server) = self.server.take() {
            server.abort();
        }
    }
}

pub struct StopModsListener(Option<JoinHandle<()>>);

impl Task for StopModsListener {
    type Output = ();
    type JsValue = ();

    fn compute(&mut self) -> Result<()> {
        if let Some(mut server) = self.0.take() {
            runtime()?.block_on(async {
                if timeout(Duration::from_secs(5), &mut server).await.is_err() {
                    server.abort();
                    let _ = server.await;
                }
            });
        }
        Ok(())
    }

    fn resolve(&mut self, _: Env, _: ()) -> Result<()> {
        Ok(())
    }
}

async fn handle(State(state): State<Arc<ApiState>>, request: Request) -> Response {
    let mut input = json!({
        "method": request.method().as_str(),
        "path": request.uri().path(),
        "allowMcp": state.allow_mcp.load(Ordering::Relaxed)
    });
    let route = mods::route(&input);
    if route == "rpc" {
        let body = timeout(
            Duration::from_secs(30),
            to_bytes(request.into_body(), usize::MAX),
        )
        .await;
        let Ok(Ok(body)) = body else {
            return response(&json!({"status": 400, "body": {"error": "Invalid request body"}}));
        };
        input["body"] = json!(String::from_utf8_lossy(&body));
    }
    if route == "rpc" || route == "status" {
        let (reply, received) = oneshot::channel();
        let status = state.host.call_with_return_value(
            "snapshot".into(),
            ThreadsafeFunctionCallMode::NonBlocking,
            move |snapshot: String| {
                let _ = reply.send(serde_json::from_str::<Value>(&snapshot).unwrap_or(Value::Null));
                Ok(())
            },
        );
        if status != Status::Ok {
            return response(&json!({"status": 503}));
        }
        let Ok(Ok(snapshot)) = timeout(Duration::from_secs(5), received).await else {
            return response(&json!({"status": 503}));
        };
        input["snapshot"] = snapshot;
    }
    let result = mods::respond(&input);
    if result["rumble"] == true {
        state
            .host
            .call("rumble".into(), ThreadsafeFunctionCallMode::NonBlocking);
    }
    response(&result)
}

fn response(result: &Value) -> Response {
    let status = result["status"].as_u64().unwrap_or(500) as u16;
    let mut response = Response::builder()
        .status(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR))
        .header("Access-Control-Allow-Origin", "*")
        .header("Access-Control-Allow-Methods", "GET, POST, OPTIONS")
        .header(
            "Access-Control-Allow-Headers",
            "Content-Type, Authorization",
        );
    let body = if let Some(body) = result.get("body") {
        response = response.header(CONTENT_TYPE, "application/json");
        Body::from(body.to_string())
    } else {
        Body::empty()
    };
    response
        .body(body)
        .expect("Mods API response uses valid headers")
}
