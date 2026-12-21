//! A zip archive written as a stream, its entries stored as they are, for an export with files.

use std::collections::VecDeque;

use futures_util::{Stream, StreamExt};
use laravel::storage::{ByteStream, Bytes, Disk};

/// What an entry holds: bytes, or a file on the disk the archive reads from.
pub(crate) enum Source {
    Bytes(Vec<u8>),
    File(String),
}

/// The archive of `entries`, each a name and its contents, read from `disk` for a file, one
/// chunk at a time: a file's contents are never all in memory. Entries are stored, not
/// compressed, as the files an organization keeps, images and PDFs, are compressed already.
// ponytail: no ZIP64, so an archive past 4 GiB or 65,535 entries fails; add ZIP64's records when
// an organization's files grow past that.
pub(crate) fn stream(
    disk: Disk,
    entries: Vec<(String, Source)>,
) -> impl Stream<Item = laravel::Result<Bytes>> + Send + 'static {
    let writer = Writer {
        disk,
        entries: entries.into(),
        open: None,
        offset: 0,
        central: Vec::new(),
        count: 0,
        time: dos_time(&laravel::now()),
        done: false,
    };
    futures_util::stream::try_unfold(writer, |mut writer| async move {
        let chunk = writer.next().await?;
        Ok(chunk.map(|chunk| (Bytes::from(chunk), writer)))
    })
}

/// An entry whose file is being read.
struct Open {
    name: String,
    offset: u32,
    crc: u32,
    size: u64,
    file: ByteStream,
}

struct Writer {
    disk: Disk,
    entries: VecDeque<(String, Source)>,
    open: Option<Open>,
    offset: u64,
    central: Vec<u8>,
    count: u16,
    /// The entries' modification time and date, as DOS keeps them.
    time: (u16, u16),
    done: bool,
}

impl Writer {
    /// The archive's next chunk, or `None` after its end.
    async fn next(&mut self) -> laravel::Result<Option<Vec<u8>>> {
        if let Some(open) = &mut self.open {
            if let Some(chunk) = open.file.next().await {
                let chunk = chunk?;
                open.crc = crc32(open.crc, &chunk);
                open.size += chunk.len() as u64;
                return self.written(chunk.to_vec()).map(Some);
            }
            let Open {
                name,
                offset,
                crc,
                size,
                ..
            } = self.open.take().expect("an open entry");
            return self.finish(&name, offset, crc, size).map(Some);
        }
        if let Some((name, source)) = self.entries.pop_front() {
            let offset = fits(self.offset)?;
            let mut chunk = self.local_header(&name);
            match source {
                Source::Bytes(bytes) => {
                    let crc = crc32(0, &bytes);
                    let size = bytes.len() as u64;
                    chunk.extend_from_slice(&bytes);
                    let mut chunk = self.written(chunk)?;
                    chunk.extend(self.finish(&name, offset, crc, size)?);
                    return Ok(Some(chunk));
                }
                Source::File(path) => {
                    self.open = Some(Open {
                        name,
                        offset,
                        crc: 0,
                        size: 0,
                        file: self.disk.read_stream(&path).await?.stream,
                    });
                    return self.written(chunk).map(Some);
                }
            }
        }
        if self.done {
            return Ok(None);
        }
        self.done = true;
        let size = fits(self.central.len() as u64)?;
        let offset = fits(self.offset)?;
        let mut end = std::mem::take(&mut self.central);
        end.extend_from_slice(&0x0605_4b50_u32.to_le_bytes());
        end.extend_from_slice(&[0; 4]); // this disk, and the directory's
        end.extend_from_slice(&self.count.to_le_bytes());
        end.extend_from_slice(&self.count.to_le_bytes());
        end.extend_from_slice(&size.to_le_bytes());
        end.extend_from_slice(&offset.to_le_bytes());
        end.extend_from_slice(&[0; 2]); // no comment
        Ok(Some(end))
    }

    /// Counts `chunk` into the archive's offset.
    fn written(&mut self, chunk: Vec<u8>) -> laravel::Result<Vec<u8>> {
        self.offset += chunk.len() as u64;
        fits(self.offset)?;
        Ok(chunk)
    }

    /// An entry's header, whose sizes and CRC follow its data, in a data descriptor.
    fn local_header(&self, name: &str) -> Vec<u8> {
        let mut header = 0x0403_4b50_u32.to_le_bytes().to_vec();
        header.extend_from_slice(&self.fields(0, 0, 0));
        header.extend_from_slice(&u16::try_from(name.len()).unwrap_or(u16::MAX).to_le_bytes());
        header.extend_from_slice(&[0; 2]); // no extra field
        header.extend_from_slice(name.as_bytes());
        header
    }

    /// The data descriptor that ends an entry, with its record in the central directory.
    fn finish(&mut self, name: &str, offset: u32, crc: u32, size: u64) -> laravel::Result<Vec<u8>> {
        let size = fits(size)?;
        self.count = self.count.checked_add(1).ok_or_else(too_large)?;
        let mut descriptor = 0x0807_4b50_u32.to_le_bytes().to_vec();
        descriptor.extend_from_slice(&crc.to_le_bytes());
        descriptor.extend_from_slice(&size.to_le_bytes());
        descriptor.extend_from_slice(&size.to_le_bytes());

        self.central
            .extend_from_slice(&0x0201_4b50_u32.to_le_bytes());
        self.central.extend_from_slice(&20_u16.to_le_bytes()); // made by: zip 2.0
        self.central
            .extend_from_slice(&self.fields(crc, size, size));
        self.central
            .extend_from_slice(&u16::try_from(name.len()).unwrap_or(u16::MAX).to_le_bytes());
        // No extra field or comment, disk 0, no attributes...
        self.central.extend_from_slice(&[0; 12]);
        self.central.extend_from_slice(&offset.to_le_bytes());
        self.central.extend_from_slice(name.as_bytes());
        self.written(descriptor)
    }

    /// The fields a local header and a central record share, from the version needed to the
    /// uncompressed size.
    fn fields(&self, crc: u32, compressed: u32, size: u32) -> Vec<u8> {
        let mut fields = 20_u16.to_le_bytes().to_vec(); // needs zip 2.0, for the descriptor
        // Sizes in a data descriptor, and the name in UTF-8...
        fields.extend_from_slice(&0x0808_u16.to_le_bytes());
        fields.extend_from_slice(&[0; 2]); // stored
        fields.extend_from_slice(&self.time.0.to_le_bytes());
        fields.extend_from_slice(&self.time.1.to_le_bytes());
        fields.extend_from_slice(&crc.to_le_bytes());
        fields.extend_from_slice(&compressed.to_le_bytes());
        fields.extend_from_slice(&size.to_le_bytes());
        fields
    }
}

/// `value` as a zip's 32-bit size or offset.
fn fits(value: u64) -> laravel::Result<u32> {
    u32::try_from(value).map_err(|_| too_large())
}

fn too_large() -> laravel::Error {
    laravel::abort_with(
        500,
        "The export is past 4 GiB or 65,535 files, more than a zip without ZIP64 holds.",
    )
}

/// A time as DOS keeps it, to the two seconds, from 1980.
fn dos_time(now: &laravel::time::ZonedDateTime) -> (u16, u16) {
    let time =
        ((now.hour() as u16) << 11) | ((now.minute() as u16) << 5) | (now.second() as u16 / 2);
    let year = u16::try_from(now.year() - 1980).unwrap_or(0);
    let date = (year << 9) | ((now.month() as u16) << 5) | now.day() as u16;
    (time, date)
}

/// The CRC-32 a zip keeps of each entry, carried on from `crc` over `bytes`.
fn crc32(crc: u32, bytes: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0; 256];
        let mut i = 0;
        while i < 256 {
            let mut crc = i as u32;
            let mut bit = 0;
            while bit < 8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
                bit += 1;
            }
            table[i] = crc;
            i += 1;
        }
        table
    };
    !bytes.iter().fold(!crc, |crc, &byte| {
        TABLE[((crc ^ u32::from(byte)) & 0xFF) as usize] ^ (crc >> 8)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_crc_is_zips_and_carries_on_over_chunks() {
        assert_eq!(crc32(0, b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(crc32(0, b"1234"), b"56789"), 0xCBF4_3926);
    }
}
