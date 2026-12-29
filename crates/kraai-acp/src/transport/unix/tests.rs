use futures::{AsyncBufReadExt, AsyncReadExt, StreamExt, io::BufReader};
use kraai_test_support::{HANG_TIMEOUT, hang_guard};
use tokio_util::sync::CancellationToken;

use super::*;
use crate::transport::{Budget, ENVELOPE_BYTES, cancel_when_finished, write_frame};

#[tokio::test]
async fn pipe_drains_a_frame_larger_than_its_capacity_before_eof() {
    let (reader, writer) = io::pipe().unwrap();
    let (reader, _reader_flags) = input(reader).unwrap();
    let (mut writer, writer_flags) = output(writer).unwrap();
    assert!(matches!(reader, Either::Left(_)));
    assert!(matches!(writer, Either::Left(_)));

    let closed = CancellationToken::new();
    let mut lines = Box::pin(cancel_when_finished(
        BufReader::new(reader).lines(),
        closed.clone(),
    ));
    assert!(futures::poll!(lines.next()).is_pending());
    let params = format!(r#"{{"text":"{}"}}"#, "x".repeat(2 * 1024 * 1024));
    let line = format!(r#"{{"method":"session/update","params":{params}}}"#);
    let bytes = params.len() + ENVELOPE_BYTES;
    let budget = Budget::new(bytes);
    budget.reserve(bytes).unwrap();
    let write = async {
        write_frame(&mut writer, &line, &budget, &closed, HANG_TIMEOUT)
            .await
            .unwrap();
        drop((writer, writer_flags));
    };
    let read = async {
        assert_eq!(lines.next().await.unwrap().unwrap(), line);
        assert!(!closed.is_cancelled());
        assert!(lines.next().await.is_none());
    };
    hang_guard(futures::future::join(write, read))
        .await
        .unwrap();
    assert!(closed.is_cancelled());
    budget.reserve(bytes).unwrap();
}

#[tokio::test]
async fn cancelling_a_pending_read_restores_only_the_flags_we_changed() {
    let (reader, writer) = io::pipe().unwrap();
    let read_flags = fcntl_getfl(&reader).unwrap();
    let write_flags = fcntl_getfl(&writer).unwrap() | OFlags::NONBLOCK;
    fcntl_setfl(&writer, write_flags).unwrap();
    let mut pending = Box::pin(async {
        let (mut input, _read_flags) = input(reader.try_clone().unwrap()).unwrap();
        let _output = output(writer.try_clone().unwrap()).unwrap();
        input.read(&mut [0]).await.unwrap()
    });
    assert!(futures::poll!(pending.as_mut()).is_pending());
    assert_eq!(fcntl_getfl(&reader).unwrap(), read_flags | OFlags::NONBLOCK);
    drop(pending);
    assert_eq!(fcntl_getfl(&reader).unwrap(), read_flags);
    assert_eq!(fcntl_getfl(&writer).unwrap(), write_flags);
}

#[tokio::test]
async fn a_disconnected_reader_surfaces_the_pipe_error() {
    let (reader, writer) = io::pipe().unwrap();
    let (mut writer, _flags) = output(writer).unwrap();
    drop(reader);
    let result = hang_guard(write_frame(
        &mut writer,
        "{}",
        &Budget::new(0),
        &CancellationToken::new(),
        HANG_TIMEOUT,
    ))
    .await
    .unwrap();
    assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::BrokenPipe));
}

#[test]
fn failed_registration_restores_the_inherited_pipe_flags() {
    let (reader, _writer) = io::pipe().unwrap();
    let flags = fcntl_getfl(&reader).unwrap();
    let result = open(reader.try_clone().unwrap(), |fd| {
        fcntl_setfl(fd, flags | OFlags::NONBLOCK)?;
        Err::<(), _>(io::Error::from(io::ErrorKind::OutOfMemory))
    });
    assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::OutOfMemory));
    assert_eq!(fcntl_getfl(&reader).unwrap(), flags);
}

#[test]
fn regular_files_keep_the_blocking_adapter_and_flags() {
    let file = tempfile::tempfile().unwrap();
    let flags = fcntl_getfl(&file).unwrap();
    let reader = input(file.try_clone().unwrap()).unwrap();
    let writer = output(file.try_clone().unwrap()).unwrap();
    assert!(matches!(reader, (Either::Right(_), None)));
    assert!(matches!(writer, (Either::Right(_), None)));
    assert_eq!(fcntl_getfl(&file).unwrap(), flags);
}
