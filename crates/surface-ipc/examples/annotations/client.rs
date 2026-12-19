use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    env,
    fs::File,
    io::{BufRead, BufReader, Write},
    time::Instant,
};
use uds_windows::UnixStream;

struct Page {
    handle: String,
    instance: String,
}

struct Client {
    stream: BufReader<UnixStream>,
    queue: VecDeque<Value>,
    next: u64,
    start: Instant,
    log: Option<File>,
}

impl Client {
    fn connect() -> Result<Self> {
        let path = env::var("ORZMA_SOCK").context("run this example inside laztty")?;
        let caps = env::var("LAZTTY_ORZMA_EXT")?;
        ensure!(
            env::var("LAZTTY_ORZMA_EXT_SOCK")? == path
                && ["offset1", "zindex1", "viewport1", "relative1", "update1"]
                    .iter()
                    .all(|token| caps.split(',').any(|name| name == *token)),
            "this pane does not offer all five placement extensions"
        );
        let mut client = Self {
            stream: BufReader::new(UnixStream::connect(path)?),
            queue: VecDeque::new(),
            next: 0,
            start: Instant::now(),
            log: env::var_os("LAZTTY_ANNOTATION_LOG")
                .map(File::create_new)
                .transpose()?,
        };
        client.send(json!({"op":"hello","token":env::var("ORZMA_TOKEN")?}))?;
        Ok(client)
    }

    fn record(&mut self, kind: &str, details: &Value) -> Result<()> {
        if let Some(log) = &mut self.log {
            writeln!(
                log,
                "{}",
                json!({"elapsedUs":self.start.elapsed().as_micros(),"kind":kind,"data":details})
            )?;
        }
        Ok(())
    }

    fn send(&mut self, msg: Value) -> Result<()> {
        writeln!(self.stream.get_mut(), "{msg}")?;
        Ok(())
    }

    fn read(&mut self) -> Result<Value> {
        let mut line = String::new();
        ensure!(self.stream.read_line(&mut line)? > 0, "pane disconnected");
        Ok(serde_json::from_str(&line)?)
    }

    fn register(&mut self, role: &str) -> Result<Page> {
        let html = include_str!("page.html").replace("__ROLE__", role).replace(
            "__TRACE__",
            if self.log.is_some() { "true" } else { "false" },
        );
        self.send(json!({"op":"register","kind":"inline","html":html}))?;
        let reply = self.read()?;
        ensure!(reply["ok"] == true, "register: {reply}");
        Ok(Page {
            handle: reply["handle"].as_str().context("handle")?.to_owned(),
            instance: reply["instance"].as_str().context("instance")?.to_owned(),
        })
    }

    // Only calls need deferred dispatch. Reply to excess calls immediately
    // and keep reading until the placement's own result arrives.
    fn place(&mut self, mut command: Value) -> Result<()> {
        self.next += 1;
        let request_id = self.next.to_string();
        command["reqId"] = json!(request_id);
        let expected = format!("{}_result", command["op"].as_str().context("placement op")?);
        self.record("request", &command)?;
        self.send(command)?;
        loop {
            let msg = self.read()?;
            if msg["op"] == expected && msg["reqId"] == request_id {
                self.record("result", &msg)?;
                ensure!(msg["ok"] == true, "placement: {msg}");
                return Ok(());
            }
            if msg["op"] != "call" {
                self.record("push", &msg)?;
            } else if self.queue.len() < 128 {
                self.queue.push_back(msg);
            } else {
                self.send(json!({"op":"reply","reqId":msg["reqId"],"ok":false,
                    "error":"too many queued calls"}))?;
            }
        }
    }
}

#[derive(Default)]
struct Drawing {
    // Each append commits the strokes, the operation ID and its revision
    // (1-based position) together. This demo keeps revisions in CLI memory.
    revisions: Vec<Value>,
    editing: bool,
}

impl Drawing {
    fn load(&self) -> Value {
        json!({"revision":self.revisions.len(),"strokes":self.revisions.last().map(|s|&s["strokes"]).cloned().unwrap_or(json!([])),"editing":self.editing})
    }

    fn find(&self, id: &Value) -> Option<usize> {
        self.revisions.iter().position(|s| s["operationId"] == *id)
    }

    fn save(&mut self, request: &Value) -> Result<Value> {
        let id = &request["operationId"];
        ensure!(
            id.as_str().is_some_and(|s| !s.is_empty()) && request["strokes"].is_array(),
            "invalid save"
        );
        if let Some(index) = self.find(id) {
            ensure!(
                self.revisions[index] == *request,
                "operation ID reused with different content"
            );
            return Ok(json!({"revision":index+1}));
        }
        if request["baseRevision"] != self.revisions.len() {
            return Ok(json!({"conflict":true,"revision":self.revisions.len()}));
        }
        self.revisions.push(request.clone());
        Ok(json!({"revision":self.revisions.len()}))
    }
}

struct Gallery {
    card: Page,
    viewer: Page,
    ink: Page,
    drawing: Drawing,
}

impl Gallery {
    fn open(&mut self, client: &mut Client) -> Result<()> {
        client.place(json!({"op":"laztty.mount","instance":self.viewer.instance,
            "viewport":{"row":2,"col":1},"rows":18,"cols":64,
            "offset":{"x":4,"y":5},"zindex":10}))?;
        client.place(json!({"op":"laztty.mount","instance":self.ink.instance,
            "relative_to":{"instance":self.viewer.instance,"row":0,"col":0},
            "rows":18,"cols":64,"zindex":11,"interactive":self.drawing.editing}))
    }

    fn call(&mut self, client: &mut Client, msg: &Value) -> Result<Value> {
        let params = &msg["params"];
        ensure!(params["documentId"] == "summit", "unknown document");
        let source = &msg["instance"];
        match msg["method"].as_str().unwrap_or_default() {
            "open" if *source == self.card.instance => self.open(client)?,
            "edit" | "finish"
                if *source == self.viewer.instance || *source == self.ink.instance =>
            {
                let editing = msg["method"] == "edit";
                client.place(json!({"op":"laztty.update","instance":self.ink.instance,"interactive":editing}))?;
                self.drawing.editing = editing;
            }
            "close" if *source == self.viewer.instance => (),
            "load_annotations" => return Ok(self.drawing.load()),
            "save_annotations" if *source == self.ink.instance => return self.drawing.save(params),
            "operation_status" => {
                return Ok(
                    json!({"revision":self.drawing.find(&params["operationId"]).map(|i|i+1)}),
                );
            }
            _ => bail!("unsupported action"),
        }
        Ok(json!(true))
    }

    fn dispatch(&mut self, client: &mut Client, msg: Value) -> Result<()> {
        if msg["op"] != "call" {
            client.record("push", &msg)?;
            return Ok(());
        }
        let revision = self.drawing.revisions.len();
        let editing = self.drawing.editing;
        match self.call(client, &msg) {
            Err(error) => client.send(
                json!({"op":"reply","reqId":msg["reqId"],"ok":false,"error":error.to_string()}),
            )?,
            Ok(value) => {
                client.send(json!({"op":"reply","reqId":msg["reqId"],"ok":true,"value":value}))?;
                if msg["method"] == "close" {
                    client.send(json!({"op":"unmount","instance":self.viewer.instance}))?;
                }
                if self.drawing.revisions.len() != revision || self.drawing.editing != editing {
                    client.send(json!({"op":"emit","handle":self.ink.handle,"event":"annotations_changed",
                        "payload":{"revision":self.drawing.revisions.len(),"editing":self.drawing.editing}}))?;
                }
            }
        }
        Ok(())
    }
}

pub(super) fn run() -> Result<()> {
    let mut client = Client::connect()?;
    let mut gallery = Gallery {
        card: client.register("card")?,
        viewer: client.register("viewer")?,
        ink: client.register("ink")?,
        drawing: Drawing::default(),
    };
    println!(
        "Click the picture to enlarge it. Press Ctrl+C to end the demo.\n{}",
        "\n".repeat(10)
    );
    client.place(json!({"op":"laztty.mount","instance":gallery.card.instance,
        "at":{"row":1,"col":1},"rows":9,"cols":30}))?;
    loop {
        let msg = match client.queue.pop_front() {
            Some(msg) => msg,
            None => client.read()?,
        };
        gallery.dispatch(&mut client, msg)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placement_rejects_excess_calls_without_losing_the_result() -> Result<()> {
        let (stream, mut peer) = UnixStream::pair()?;
        let timeout = Some(std::time::Duration::from_secs(5));
        stream.set_read_timeout(timeout)?;
        peer.set_read_timeout(timeout)?;
        let mut client = Client {
            stream: BufReader::new(stream),
            queue: VecDeque::new(),
            next: 0,
            start: Instant::now(),
            log: None,
        };
        for id in 0..=128 {
            writeln!(peer, "{}", json!({"op":"call","reqId":id.to_string()}))?;
        }
        writeln!(
            peer,
            "{}",
            json!({"op":"laztty.mount_result","reqId":"1","ok":true})
        )?;
        client.place(json!({"op":"laztty.mount"}))?;
        assert_eq!(client.queue.len(), 128);
        for (id, msg) in client.queue.iter().enumerate() {
            assert_eq!(msg["reqId"], id.to_string());
        }
        let mut lines = BufReader::new(peer).lines();
        let _mount = lines.next().unwrap()?;
        let rejected: Value = serde_json::from_str(&lines.next().unwrap()?)?;
        assert_eq!(rejected["op"], "reply");
        assert_eq!(rejected["reqId"], "128");
        assert_eq!(rejected["ok"], false);
        Ok(())
    }

    #[test]
    fn save_retries_and_conflicts_leave_the_committed_drawing_intact() {
        let mut drawing = Drawing::default();
        let first = json!({"operationId":"a","baseRevision":0,"strokes":[[1]]});
        assert_eq!(drawing.save(&first).unwrap()["revision"], 1);
        let mut other = json!({"operationId":"b","baseRevision":0,"strokes":[[2]]});
        assert_eq!(drawing.save(&other).unwrap()["conflict"], true);
        other["baseRevision"] = json!(1);
        assert_eq!(drawing.save(&other).unwrap()["revision"], 2);
        assert_eq!(drawing.save(&first).unwrap()["revision"], 1);
        other["operationId"] = json!("a");
        assert!(drawing.save(&other).is_err());
        assert_eq!(drawing.load()["strokes"], json!([[2]]));
    }
}
