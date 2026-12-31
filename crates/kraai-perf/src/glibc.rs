use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;

pub(super) fn start(path: &Path) -> io::Result<()> {
    let stream = UnixStream::connect(path)?;
    std::thread::Builder::new().spawn(move || serve(stream))?;
    Ok(())
}

#[expect(
    unsafe_code,
    reason = "glibc exposes allocator diagnostics only through C"
)]
fn serve(mut stream: UnixStream) -> io::Result<()> {
    let mut request = [0];
    while stream.read_exact(&mut request).is_ok() {
        let released = match request {
            [0] => false,
            [1] => unsafe { libc::malloc_trim(0) != 0 },
            _ => break,
        };
        let info = unsafe { libc::mallinfo2() };
        stream.write_all(&[u8::from(released)])?;
        for bytes in [info.uordblks, info.fordblks, info.hblkhd] {
            stream.write_all(&(bytes as u64).to_be_bytes())?;
        }
    }
    Ok(())
}
