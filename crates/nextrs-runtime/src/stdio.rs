//! `fs.write`/`fs.writeSync` and `fs.fsync`/`fs.fsyncSync` on file
//! descriptors 1 and 2 (02_node.js): pino's default destination
//! (sonic-boom) logs to standard output this way.
//!
//! The descriptor numbers only select this process's standard output or
//! error, written through Rust's handles (the ones `console` and
//! `process.stdout` reach through deno_core's `op_print`, so their writes
//! do not interleave within a call). JavaScript never names a raw
//! descriptor: every other number is `EBADF`, as Node reports for a
//! descriptor that is not open, and no file can be opened for writing.

use std::io::{self, Write};

use deno_core::op2;
use deno_error::JsErrorBox;

enum Stdio {
    Out,
    Err,
}

fn stdio(fd: i32) -> Result<Stdio, JsErrorBox> {
    match fd {
        1 => Ok(Stdio::Out),
        2 => Ok(Stdio::Err),
        _ => Err(error(&io::Error::from_raw_os_error(libc::EBADF))),
    }
}

/// `CODE (errno): reason`, with libuv's code, number and wording (what
/// Node reports); 02_node.js builds Node's error from it.
fn error(error: &io::Error) -> JsErrorBox {
    let errno = error.raw_os_error().unwrap_or(0);
    let (code, reason) = match errno {
        libc::EBADF => ("EBADF", "bad file descriptor"),
        libc::EINVAL => ("EINVAL", "invalid argument"),
        libc::EPIPE => ("EPIPE", "broken pipe"),
        libc::EAGAIN => ("EAGAIN", "resource temporarily unavailable"),
        libc::EIO => ("EIO", "i/o error"),
        libc::ENOSPC => ("ENOSPC", "no space left on device"),
        libc::EDQUOT => ("EDQUOT", "disk quota exceeded"),
        libc::EFBIG => ("EFBIG", "file too large"),
        libc::EROFS => ("EROFS", "read-only file system"),
        _ => {
            return JsErrorBox::generic(format!("UNKNOWN (-4094): unknown error: {error}"));
        }
    };
    JsErrorBox::generic(format!("{code} (-{errno}): {reason}"))
}

/// Writes all of `data`. As deno_core's `op_print`: the descriptor may be
/// non-blocking (another process sharing the pipe can set `O_NONBLOCK`),
/// and `write_all` does not retry `WouldBlock`.
fn write_all(out: &mut impl Write, mut data: &[u8]) -> io::Result<()> {
    while !data.is_empty() {
        match out.write(data) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => data = &data[n..],
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::yield_now(),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    out.flush()
}

/// Writes `data` to standard output (1) or error (2); returns the number
/// of bytes written (all of them).
#[op2(fast)]
pub(crate) fn op_nextrs_stdio_write(
    #[smi] fd: i32,
    #[buffer] data: &[u8],
) -> Result<f64, JsErrorBox> {
    let result = match stdio(fd)? {
        Stdio::Out => write_all(&mut io::stdout().lock(), data),
        Stdio::Err => write_all(&mut io::stderr().lock(), data),
    };
    result.map_err(|e| error(&e))?;
    Ok(data.len() as f64)
}

/// Flushes Rust's buffer of standard output (1) or error (2), then
/// `fsync`s it: succeeds when the stream is a file, fails with `EINVAL`
/// for a pipe or terminal, as in Node. On a file it waits for the disk.
fn fsync(fd: i32) -> Result<(), JsErrorBox> {
    let flushed = match stdio(fd)? {
        Stdio::Out => io::stdout().lock().flush(),
        Stdio::Err => io::stderr().lock().flush(),
    };
    flushed.map_err(|e| error(&e))?;
    // SAFETY: fsync takes no pointers; descriptors 1 and 2 are this
    // process's own standard streams.
    if unsafe { libc::fsync(fd) } == 0 {
        Ok(())
    } else {
        Err(error(&io::Error::last_os_error()))
    }
}

/// `fs.fsyncSync`: blocks the isolate until the disk answers, as Node
/// blocks its event loop.
#[op2(fast)]
pub(crate) fn op_nextrs_stdio_fsync(#[smi] fd: i32) -> Result<(), JsErrorBox> {
    fsync(fd)
}

/// `fs.fsync`: off the isolate thread, as Node runs it on its threadpool
/// (on a busy disk one can take seconds). One at a time per process: they
/// sync the same streams, and waiting callers hold no thread.
#[op2]
pub(crate) async fn op_nextrs_stdio_fsync_async(#[smi] fd: i32) -> Result<(), JsErrorBox> {
    static ONE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    stdio(fd)?;
    let permit = ONE
        .acquire()
        .await
        .map_err(|_| JsErrorBox::generic("EIO (-5): i/o error"))?;
    // The permit goes with the fsync, not with this future: an isolate torn
    // down while one is running must not let a second one start.
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        fsync(fd)
    })
    .await
    .map_err(|_| JsErrorBox::generic("EIO (-5): i/o error"))?
}
