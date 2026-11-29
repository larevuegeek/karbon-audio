//! Source lue par fenêtres de 64 Kio : les nombreuses petites lectures des tags (frames
//! ID3, items APE, fin de fichier) tombent dans la fenêtre courante et ne coûtent qu'une
//! requête par fenêtre, ce qui compte sur un partage réseau. Les déplacements sont libres.

use std::io::{self, Read, Seek, SeekFrom};

const WINDOW: usize = 64 << 10;

pub(crate) struct CachedSource<R> {
    inner: R,
    window: Vec<u8>,
    /// Position de la fenêtre dans le fichier.
    start: u64,
    position: u64,
    len: u64,
}

impl<R: Read + Seek> CachedSource<R> {
    pub(crate) fn new(mut inner: R) -> io::Result<Self> {
        let len = inner.seek(SeekFrom::End(0))?;
        inner.seek(SeekFrom::Start(0))?;
        Ok(Self { inner, window: Vec::with_capacity(WINDOW), start: 0, position: 0, len })
    }

    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    /// Charge la fenêtre qui commence à `start`.
    fn fill(&mut self, start: u64) -> io::Result<()> {
        let size = (self.len.saturating_sub(start)).min(WINDOW as u64) as usize;
        self.window.resize(size, 0);
        self.inner.seek(SeekFrom::Start(start))?;
        let mut filled = 0;
        while filled < size {
            match self.inner.read(&mut self.window[filled..]) {
                Ok(0) => break,
                Ok(count) => filled += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        self.window.truncate(filled);
        self.start = start;
        Ok(())
    }

    /// Prépare la fenêtre qui finit au bout du fichier (lecture des tags de fin).
    pub(crate) fn prefetch_tail(&mut self) -> io::Result<()> {
        let start = self.len.saturating_sub(WINDOW as u64);
        if !(start >= self.start && self.len <= self.start + self.window.len() as u64) {
            self.fill(start)?;
        }
        Ok(())
    }
}

impl<R: Read + Seek> Read for CachedSource<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.position >= self.len || buffer.is_empty() {
            return Ok(0);
        }
        let in_window = self.position >= self.start && self.position < self.start + self.window.len() as u64;
        if !in_window {
            // Grande lecture : directe, sans passer par la fenêtre.
            if buffer.len() >= WINDOW {
                self.inner.seek(SeekFrom::Start(self.position))?;
                let count = self.inner.read(buffer)?;
                self.position += count as u64;
                return Ok(count);
            }
            self.fill(self.position)?;
        }
        let offset = (self.position - self.start) as usize;
        let count = buffer.len().min(self.window.len() - offset);
        buffer[..count].copy_from_slice(&self.window[offset..offset + count]);
        self.position += count as u64;
        Ok(count)
    }
}

impl<R: Read + Seek> Seek for CachedSource<R> {
    fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
        let position = match target {
            SeekFrom::Start(position) => Some(position),
            SeekFrom::End(delta) => self.len.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
        };
        self.position = position.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Position négative"))?;
        Ok(self.position)
    }
}
