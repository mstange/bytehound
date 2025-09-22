use byteorder::{LittleEndian, ReadBytesExt};
use parking_lot::Mutex;
use std::cmp::min;
use std::io;
use std::marker::PhantomData;
use std::sync::Arc;
use std::thread;

pub struct Lz4Reader<F: io::Read + Send> {
    phantom: PhantomData<F>,
    output_rx: crossbeam_channel::Receiver<(u64, Vec<u8>)>,
    queue: Vec<(u64, Vec<u8>)>,
    counter: u64,
    buffer: Vec<u8>,
    position: usize,
    error: Arc<Mutex<Option<io::Error>>>,
}

fn read_chunk(fp: &mut impl io::Read, buffer: &mut Vec<u8>) -> Result<(Vec<u8>, bool), io::Error> {
    let kind = fp.read_u8()?;
    if kind != 1 && kind != 2 {
        unimplemented!();
    }

    let length = fp.read_u32::<LittleEndian>()? as usize;
    buffer.clear();
    buffer.resize(length, 0);

    fp.read_exact(buffer)?;
    let chunk = std::mem::take(buffer);
    Ok((chunk, kind == 1))
}

impl<F: io::Read + Send + 'static> Lz4Reader<F> {
    pub fn new(mut fp: F) -> Self {
        let thread_count = 1;
        let (decompress_tx, decompress_rx) = crossbeam_channel::bounded(4);
        let (output_tx, output_rx) = crossbeam_channel::bounded(4);
        let error_arc = Arc::new(Mutex::new(None));
        let error_arc_clone = error_arc.clone();

        let output_tx_clone = output_tx.clone();
        thread::spawn(move || {
            let mut buffer = Vec::new();
            let mut counter = 0;
            loop {
                let (chunk, is_compressed) = match read_chunk(&mut fp, &mut buffer) {
                    Ok(chunk) => chunk,
                    Err(ref error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                        break;
                    }
                    Err(error) => {
                        *error_arc_clone.lock() = Some(error);
                        break;
                    }
                };

                if is_compressed {
                    if decompress_tx.send((counter, chunk)).is_err() {
                        break;
                    }
                } else if output_tx_clone.send((counter, chunk)).is_err() {
                    break;
                }

                counter += 1;
            }
        });

        for _ in 0..thread_count {
            let decompress_rx = decompress_rx.clone();
            let output_tx = output_tx.clone();
            thread::spawn(move || {
                let mut output = Vec::new();
                while let Ok((counter, input)) = decompress_rx.recv() {
                    output.clear();
                    if let Ok(()) = lz4_compress::decompress_into(&input, &mut output) {
                        if output_tx.send((counter, output.clone())).is_err() {
                            break;
                        }
                    }
                }
            });
        }

        Lz4Reader {
            phantom: PhantomData,
            output_rx,
            queue: Vec::new(),
            counter: 0,
            buffer: Vec::new(),
            position: 0,
            error: error_arc,
        }
    }
}

impl<F: io::Read + Send> Lz4Reader<F> {
    #[inline(always)]
    fn read_cached(&mut self, buf: &mut [u8]) -> usize {
        let len = min(buf.len(), self.buffer.len() - self.position);
        buf[..len].copy_from_slice(&self.buffer[self.position..self.position + len]);
        self.position += len;
        len
    }

    #[inline(never)]
    fn read_slow(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        'outer: loop {
            if self.buffer.len() - self.position > 0 {
                return Ok(self.read_cached(buf));
            }

            let index = self
                .queue
                .iter()
                .position(|(counter, _)| *counter == self.counter);
            if let Some(index) = index {
                let (_, buffer) = self.queue.swap_remove(index);
                self.buffer = buffer;
                self.position = 0;
                self.counter += 1;
                continue;
            }

            loop {
                let (counter, buffer) = match self.output_rx.recv() {
                    Ok((counter, buffer)) => (counter, buffer),
                    Err(..) => {
                        if let Some(error) = self.error.lock().take() {
                            return Err(error);
                        }

                        return Ok(0);
                    }
                };

                if counter == self.counter {
                    self.buffer = buffer;
                    self.position = 0;
                    self.counter += 1;
                    continue 'outer;
                } else {
                    self.queue.push((counter, buffer));
                }
            }
        }
    }

    #[inline(never)]
    fn read_exact_slow(&mut self, mut buf: &mut [u8]) -> io::Result<()> {
        while !buf.is_empty() {
            match io::Read::read(self, buf) {
                Ok(0) => break,
                Ok(n) => {
                    let tmp = buf;
                    buf = &mut tmp[n..];
                }
                Err(ref e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }

        if !buf.is_empty() {
            Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "failed to fill whole buffer",
            ))
        } else {
            Ok(())
        }
    }
}

impl<F: io::Read + Send> io::Read for Lz4Reader<F> {
    #[inline(always)]
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.buffer.len() - self.position > 0 {
            return Ok(self.read_cached(buf));
        }

        self.read_slow(buf)
    }

    #[inline(always)]
    fn read_exact(&mut self, buf: &mut [u8]) -> io::Result<()> {
        if self.buffer.len() - self.position >= buf.len() {
            self.read_cached(buf);
            return Ok(());
        }

        self.read_exact_slow(buf)
    }
}

