use serde_json::{Value, json};
use std::io::{self, Write};

pub struct Record {
    pub kind: &'static str,
    pub data: Value,
    pub human: String,
    pub exit: u8,
}

#[derive(Debug)]
pub struct Failure {
    pub exit: u8,
    pub code: &'static str,
    pub message: &'static str,
    pub next: &'static str,
    pub operation_id: Option<String>,
    pub key: Option<String>,
}

impl Failure {
    pub fn new(exit: u8, code: &'static str, message: &'static str, next: &'static str) -> Self {
        Self {
            exit,
            code,
            message,
            next,
            operation_id: None,
            key: None,
        }
    }
    pub fn input(message: &'static str) -> Self {
        Self::new(
            2,
            "invalid_input",
            message,
            "Check the command options and input file with mesh help.",
        )
    }
    pub fn unavailable() -> Self {
        Self::new(
            3,
            "unavailable",
            "Cannot reach the daemon.",
            "Check --runtime and verify that the daemon is running.",
        )
    }
    pub fn protocol() -> Self {
        Self::new(
            4,
            "protocol",
            "The daemon returned an incompatible response.",
            "Verify the daemon version and runtime.",
        )
    }
    pub fn report(&self, json_mode: bool) -> u8 {
        if json_mode {
            let error = json!({"code":self.code,"message":self.message,"next_step":self.next,"operation_id":self.operation_id,"key":self.key});
            if write_json(&mut io::stdout().lock(), "error", Value::Null, error).is_err() {
                return 1;
            }
        } else {
            let mut err = io::stderr().lock();
            let _ = writeln!(err, "mesh: {} {}", self.message, self.next);
            if let Some(id) = &self.operation_id {
                let _ = writeln!(err, "Operation {id}");
            }
            if let Some(key) = &self.key {
                let _ = writeln!(err, "Idempotency key {key}");
            }
        }
        self.exit
    }
}

fn write_json(out: &mut impl Write, kind: &str, data: Value, error: Value) -> io::Result<()> {
    #[derive(serde::Serialize)]
    struct Envelope<'a> {
        schema: &'static str,
        kind: &'a str,
        data: Value,
        error: Value,
    }
    let mut bytes = serde_json::to_vec(&Envelope {
        schema: "meshed.cli.v1",
        kind,
        data,
        error,
    })?;
    bytes.push(b'\n');
    out.write_all(&bytes)?;
    out.flush()
}
pub fn write_record(out: &mut impl Write, record: Record, json_mode: bool) -> io::Result<u8> {
    if json_mode {
        write_json(out, record.kind, record.data, Value::Null)?;
    } else {
        writeln!(out, "{}", record.human)?;
        out.flush()?;
    }
    Ok(record.exit)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_json_record_is_buffered_before_touching_the_pipe() {
        #[derive(Default)]
        struct Sink {
            writes: usize,
            bytes: Vec<u8>,
        }
        impl Write for Sink {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                self.writes += 1;
                self.bytes.extend_from_slice(data);
                Ok(data.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut out = Sink::default();
        write_json(
            &mut out,
            "repositories",
            json!({"repositories":[]}),
            Value::Null,
        )
        .unwrap();
        assert_eq!(out.writes, 1);
        assert!(out.bytes.ends_with(b"\n"));
        assert_eq!(
            serde_json::from_slice::<Value>(&out.bytes).unwrap(),
            json!({"schema":"meshed.cli.v1","kind":"repositories","data":{"repositories":[]},"error":null})
        );
    }
}
