use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::{
    extract::State,
    http::StatusCode,
    response::{Html, IntoResponse},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::{mpsc, Mutex},
};

type Shared = Arc<Mutex<BoardState>>;

static NEXT_CONN: AtomicU64 = AtomicU64::new(1);

struct BoardState {
    conn_id: u64,
    connected: bool,
    peer: Option<String>,
    last: Option<Value>,
    history: VecDeque<Value>,
    cmd_status: String,
    cmd_tx: Option<mpsc::Sender<String>>,
}

impl BoardState {
    fn new() -> Self {
        BoardState {
            conn_id: 0,
            connected: false,
            peer: None,
            last: None,
            history: VecDeque::with_capacity(120),
            cmd_status: String::new(),
            cmd_tx: None,
        }
    }
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

async fn board_reader(stream: TcpStream, addr: SocketAddr, shared: Shared) {
    let peer = addr.to_string();
    let conn_id = NEXT_CONN.fetch_add(1, Ordering::Relaxed);
    let (read_half, mut write_half) = stream.into_split();
    let (tx, mut rx) = mpsc::channel::<String>(32);

    tokio::spawn(async move {
        while let Some(line) = rx.recv().await {
            if write_half.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            if write_half.write_all(b"\n").await.is_err() {
                break;
            }
            let _ = write_half.flush().await;
        }
    });

    {
        let mut st = shared.lock().await;
        st.conn_id = conn_id;
        st.connected = true;
        st.peer = Some(peer.clone());
        st.cmd_tx = Some(tx);
    }
    println!("[board] connected {peer}");

    let mut lines = BufReader::new(read_half).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let line = line.trim().to_string();
        if line.is_empty() {
            continue;
        }
        let mut data: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(_) => {
                println!(
                    "[board] bad json: {}",
                    line.chars().take(120).collect::<String>()
                );
                continue;
            }
        };
        if data.get("t").and_then(Value::as_str) != Some("d") {
            continue;
        }
        data["_recv"] = json!(unix_now());
        {
            let mut st = shared.lock().await;
            st.last = Some(data.clone());
            if st.history.len() >= 120 {
                st.history.pop_front();
            }
            st.history.push_back(data.clone());
        }
        println!("[board] {data}");
    }

    {
        let mut st = shared.lock().await;
        if st.conn_id == conn_id {
            st.connected = false;
            st.peer = None;
            st.cmd_tx = None;
        }
    }
    println!("[board] disconnected {peer}");
}

async fn board_listener(shared: Shared) {
    let listener = match TcpListener::bind("0.0.0.0:9000").await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("[host] failed to bind TCP 9000: {e}");
            return;
        }
    };
    println!("[host] board TCP : 0.0.0.0:9000");
    loop {
        match listener.accept().await {
            Ok((stream, addr)) => {
                let shared = shared.clone();
                tokio::spawn(async move {
                    board_reader(stream, addr, shared).await;
                });
            }
            Err(e) => eprintln!("[host] accept error: {e}"),
        }
    }
}

async fn index() -> Html<&'static str> {
    Html(include_str!("dashboard.html"))
}

async fn api_data(State(shared): State<Shared>) -> Json<Value> {
    let st = shared.lock().await;
    let skip = st.history.len().saturating_sub(30);
    let history: Vec<Value> = st.history.iter().skip(skip).cloned().collect();
    Json(json!({
        "connected": st.connected,
        "peer": st.peer,
        "last": st.last,
        "history": history,
        "cmd_status": st.cmd_status,
    }))
}

async fn api_cmd(State(shared): State<Shared>, Json(cmd): Json<Value>) -> impl IntoResponse {
    let line = match serde_json::to_string(&cmd) {
        Ok(s) => s,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"ok": false, "error": "bad json"})),
            );
        }
    };
    let tx = { shared.lock().await.cmd_tx.clone() };
    let Some(tx) = tx else {
        return (
            StatusCode::CONFLICT,
            Json(json!({"ok": false, "message": "board not connected"})),
        );
    };
    match tx.send(line.clone()).await {
        Ok(_) => {
            {
                let mut st = shared.lock().await;
                st.cmd_status = line.clone();
            }
            println!("[cmd] {line}");
            (StatusCode::OK, Json(json!({"ok": true, "message": line})))
        }
        Err(_) => (
            StatusCode::CONFLICT,
            Json(json!({"ok": false, "message": "send failed"})),
        ),
    }
}

#[tokio::main]
async fn main() {
    let shared: Shared = Arc::new(Mutex::new(BoardState::new()));
    let app = Router::new()
        .route("/", get(index))
        .route("/api/data", get(api_data))
        .route("/api/cmd", post(api_cmd))
        .with_state(shared.clone());

    tokio::spawn(board_listener(shared));

    let web = match TcpListener::bind("0.0.0.0:8080").await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("[host] failed to bind HTTP 8080: {e}");
            return;
        }
    };
    println!("[host] web page  : http://localhost:8080");
    if let Err(e) = axum::serve(web, app).await {
        eprintln!("[host] server error: {e}");
    }
}
