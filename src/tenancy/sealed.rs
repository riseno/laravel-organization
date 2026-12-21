//! Files sealed with the organization's key, which `organization.storage().encrypted()` writes and
//! reads: AES-256-GCM over the file's bytes, a chunk at a time, under a key of the file's own.
//!
//! A sealed file is a header, `LOFILE`, the format's version, 1, and a random 32-byte salt, then
//! the file in chunks of 64 KiB, but the last, which may be shorter, down to none, each followed
//! by its 16-byte tag. The file's key is the organization's key expanded with the salt, as
//! HKDF-SHA256's expand step does, so no two files share one, and a chunk's nonce is its index,
//! with its last byte 1 for the last chunk, so no chunk can be dropped, moved or added. Each
//! chunk's associated data is the header, the organization's id and the file's path, so a file
//! decrypts only where it was written.

use aes_gcm::Aes256Gcm;
use aes_gcm::aead::{Aead, KeyInit, Nonce, Payload};
use futures_util::{Stream, StreamExt, stream};
use hmac::{Hmac, Mac};
use laravel::crypt::Encrypter;
use laravel::storage::{ByteStream, Bytes, Contents};
use sha2::Sha256;
use zeroize::Zeroize;

use crate::tenancy::encryption::encrypter_of;
use crate::tenancy::storage::OrganizationStorage;

/// What a sealed file starts with, before its version.
const MAGIC: &[u8] = b"LOFILE";
const VERSION: u8 = 1;
const SALT: usize = 32;
const HEADER: usize = MAGIC.len() + 1 + SALT;
/// How much of the file each chunk but the last holds.
const CHUNK: usize = 64 * 1024;
const TAG: usize = 16;

/// One organization's directory on a disk, its files encrypted with the organization's
/// [key](crate::Organization::encrypter), which
/// [`OrganizationStorage::encrypted`] returns. A file grows by 39 bytes, and 16 for each 64 KiB
/// begun, once at least: a 20 MB PDF by 5 KB.
///
/// ```no_run
/// # async fn example(acme: laravel_organization::Organization, photo: Vec<u8>) -> laravel::Result<()> {
/// let photos = acme.storage().disk("s3").encrypted();
/// photos.put("photos/7.jpg", photo).await?;
/// let photo = photos.get("photos/7.jpg").await?;
/// # Ok(()) }
/// ```
///
/// A file decrypts at the path it was written to, for its organization: one copied to another
/// path or another organization's directory, changed by a byte, or cut short, doesn't. To move
/// one, get it and put it again. [`put`](Self::put) and [`get`](Self::get) hold the whole file in
/// memory, as [`OrganizationStorage::put`] does; `get` has no limit of its own, where
/// [`OrganizationStorage::get`]'s is the framework's 8 MiB, as it reads only what `put` wrote. An
/// [export with files](crate::Export::with_files) decrypts them.
#[derive(Clone, Debug)]
pub struct EncryptedStorage {
    pub(crate) storage: OrganizationStorage,
}

impl EncryptedStorage {
    /// Encrypts `contents` and writes them to `path`, replacing any file there.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization, pdf: Vec<u8>) -> laravel::Result<()> {
    /// acme.storage().encrypted().put("letters/1.pdf", pdf).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Organization::encrypter`](crate::Organization::encrypter)'s, and the disk's, such as an
    /// invalid path.
    pub async fn put(&self, path: &str, contents: impl Contents) -> laravel::Result<()> {
        let encrypter = encrypter_of(self.storage.organization).await?;
        let contents = contents.into_bytes();
        let sealed = seal(
            &encrypter,
            self.storage.organization,
            &bound(path),
            stream::once(async { Ok(contents) }),
        )?;
        self.storage
            .resolve()?
            .write_stream(&self.storage.path(path), sealed)
            .await
    }

    /// The file at `path`, decrypted.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let pdf = acme.storage().encrypted().get("letters/1.pdf").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails for a file [`put`](Self::put) didn't write at this path for this organization, or
    /// that was changed or cut short since, [`Organization::encrypter`](crate::Organization::encrypter)'s,
    /// and the disk's, such as a missing file.
    pub async fn get(&self, path: &str) -> laravel::Result<Bytes> {
        let file = self
            .storage
            .resolve()?
            .read_stream(&self.storage.path(path))
            .await?;
        let (head, rest) = head(file.stream).await?;
        if !head.starts_with(MAGIC) {
            return Err(laravel::abort_with(
                500,
                format!(
                    "`{path}` isn't encrypted: `storage().encrypted().put(..)` didn't write it. Read it with `storage().get(..)`."
                ),
            ));
        }
        let encrypter = encrypter_of(self.storage.organization).await?;
        let opened = open(
            &encrypter,
            self.storage.organization,
            &bound(path),
            head,
            rest,
        )?;
        // Not sized from the file's metadata, which a file put there by hand could make huge...
        let mut contents = Vec::new();
        let mut opened = std::pin::pin!(opened);
        while let Some(chunk) = opened.next().await {
            contents.extend_from_slice(&chunk?);
        }
        Ok(contents.into())
    }

    /// Deletes the file at `path`.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// acme.storage().encrypted().delete("letters/1.pdf").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The disk's.
    pub async fn delete(&self, path: &str) -> laravel::Result<()> {
        self.storage.delete(path).await
    }
}

/// The contents of `file` as an export puts them in its zip: decrypted, if `put` sealed them,
/// with the organization's `encrypter`, at `path` relative to the organization, else as stored.
pub(crate) async fn readable(
    file: ByteStream,
    encrypter: &Encrypter,
    organization: i64,
    path: &str,
) -> laravel::Result<ByteStream> {
    let (head, rest) = head(file).await?;
    if head.starts_with(MAGIC) {
        return Ok(Box::pin(open(
            encrypter,
            organization,
            &bound(path),
            head,
            rest,
        )?));
    }
    Ok(Box::pin(
        stream::once(async { Ok(head.into()) }).chain(rest),
    ))
}

/// `path` as the disk keeps it, without empty parts and `.`, which the associated data binds.
fn bound(path: &str) -> String {
    path.split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect::<Vec<_>>()
        .join("/")
}

/// What the associated data binds of `path`, a path on the disk rather than in the organization's
/// directory, as an export's: relative to the directory, as [`EncryptedStorage`] binds it, when
/// it's there, else the whole path after a `/`, which no path in the directory starts with.
pub(crate) fn bound_on_disk(organization: i64, path: &str) -> String {
    let path = bound(path);
    match path.strip_prefix(&format!("organizations/{organization}/")) {
        Some(relative) => relative.to_owned(),
        None => format!("/{path}"),
    }
}

/// The plaintext of the sealed `file`, for `organization` at `path`, as [`bound_on_disk`] gives
/// it, a chunk at a time: its first is checked here, so a file that isn't the organization's at
/// the path, or whose header changed, fails before a response sends any of it.
pub(crate) async fn decrypted(
    file: ByteStream,
    encrypter: &Encrypter,
    organization: i64,
    path: &str,
) -> laravel::Result<ByteStream> {
    let (head, rest) = head(file).await?;
    let mut opened = Box::pin(open(encrypter, organization, path, head, rest)?);
    let first = opened.next().await.transpose()?;
    Ok(Box::pin(stream::iter(first.map(Ok)).chain(opened)))
}

/// `contents`, sealed for `organization` at `path`, as [`bound`] gives it: the header, then each
/// chunk, encrypted as the disk asks for it, so `contents` are read a chunk at a time.
pub(crate) fn seal(
    encrypter: &Encrypter,
    organization: i64,
    path: &str,
    contents: impl Stream<Item = laravel::Result<Bytes>> + Send + 'static,
) -> laravel::Result<impl Stream<Item = laravel::Result<Bytes>> + Send + 'static> {
    let mut header = [0; HEADER];
    header[..MAGIC.len()].copy_from_slice(MAGIC);
    header[MAGIC.len()] = VERSION;
    getrandom::fill(&mut header[MAGIC.len() + 1..])?;
    let sealing = Sealing {
        cipher: file_cipher(encrypter, &header),
        aad: associated(&header, organization, path),
        rest: Box::pin(contents),
        pending: Bytes::new(),
        index: 0,
        done: false,
    };
    let body = stream::try_unfold(sealing, |mut sealing| async move {
        if sealing.done {
            return Ok(None);
        }
        let mut chunk = Vec::with_capacity(CHUNK);
        // A chunk is the last when nothing follows it, so read a byte past it first...
        loop {
            if sealing.pending.is_empty() {
                match sealing.rest.next().await {
                    Some(piece) => sealing.pending = piece?,
                    None => break,
                }
            } else if chunk.len() == CHUNK {
                break;
            } else {
                let take = sealing.pending.len().min(CHUNK - chunk.len());
                chunk.extend_from_slice(&sealing.pending.split_to(take));
            }
        }
        // ...so an empty file is one empty chunk, whose tag says it's all there is.
        let last = sealing.pending.is_empty();
        let payload = Payload {
            msg: &chunk,
            aad: &sealing.aad,
        };
        let sealed = sealing
            .cipher
            .encrypt(&nonce(sealing.index, last), payload)
            .expect("GCM encrypts up to 64 GiB at once");
        sealing.index += 1;
        sealing.done = last;
        Ok(Some((Bytes::from(sealed), sealing)))
    });
    Ok(stream::once(async move { Ok(Bytes::copy_from_slice(&header)) }).chain(body))
}

/// A file being sealed.
struct Sealing {
    cipher: Aes256Gcm,
    aad: Vec<u8>,
    rest: ByteStream,
    /// What's been read of the file and not yet sealed.
    pending: Bytes,
    index: u64,
    done: bool,
}

/// The plaintext of a sealed file whose first bytes, its header and maybe more, are `head`, and
/// whose `rest` follows, a chunk at a time, each checked before it's given.
fn open(
    encrypter: &Encrypter,
    organization: i64,
    path: &str,
    head: Vec<u8>,
    rest: ByteStream,
) -> laravel::Result<impl Stream<Item = laravel::Result<Bytes>> + Send + 'static> {
    if head.len() < HEADER || head[MAGIC.len()] != VERSION {
        return Err(undecryptable(path));
    }
    let header = &head[..HEADER];
    let opening = Opening {
        cipher: file_cipher(encrypter, header),
        aad: associated(header, organization, path),
        rest,
        buffer: head[HEADER..].to_vec(),
        index: 0,
        done: false,
        path: path.to_owned(),
    };
    Ok(stream::try_unfold(opening, |mut opening| async move {
        if opening.done {
            return Ok(None);
        }
        // A chunk is the last when nothing follows it, so read past it first...
        while opening.buffer.len() <= CHUNK + TAG {
            match opening.rest.next().await {
                Some(chunk) => opening.buffer.extend_from_slice(&chunk?),
                None => break,
            }
        }
        let last = opening.buffer.len() <= CHUNK + TAG;
        let length = opening.buffer.len().min(CHUNK + TAG);
        let payload = Payload {
            msg: &opening.buffer[..length],
            aad: &opening.aad,
        };
        let chunk = opening
            .cipher
            .decrypt(&nonce(opening.index, last), payload)
            .map_err(|_| undecryptable(&opening.path))?;
        opening.buffer.drain(..length);
        opening.index += 1;
        opening.done = last;
        Ok(Some((Bytes::from(chunk), opening)))
    }))
}

/// A sealed file being opened.
struct Opening {
    cipher: Aes256Gcm,
    aad: Vec<u8>,
    rest: ByteStream,
    /// What's been read of the file and not yet decrypted.
    buffer: Vec<u8>,
    index: u64,
    done: bool,
    path: String,
}

/// A file's first bytes, read up to a header's length or the file's end, and the rest of it.
async fn head(mut file: ByteStream) -> laravel::Result<(Vec<u8>, ByteStream)> {
    let mut head = Vec::new();
    while head.len() < HEADER {
        match file.next().await {
            Some(chunk) => head.extend_from_slice(&chunk?),
            None => break,
        }
    }
    Ok((head, file))
}

/// The file's key: the organization's, expanded with the header, which holds the file's salt, as
/// HKDF-SHA256's expand step does with the label and the header as its info.
fn file_cipher(encrypter: &Encrypter, header: &[u8]) -> Aes256Gcm {
    let mut mac = Hmac::<Sha256>::new_from_slice(encrypter.key()).expect("HMAC takes any key");
    mac.update(b"laravel_organization:file:");
    mac.update(header);
    mac.update(&[1]);
    let mut key = mac.finalize().into_bytes();
    let cipher = Aes256Gcm::new(&key);
    key.as_mut_slice().zeroize();
    cipher
}

/// What each chunk's tag covers besides the chunk: the header, the organization and the path.
fn associated(header: &[u8], organization: i64, path: &str) -> Vec<u8> {
    [header, &organization.to_be_bytes(), path.as_bytes()].concat()
}

/// A chunk's nonce: its index, and whether it's the last.
fn nonce(index: u64, last: bool) -> Nonce<Aes256Gcm> {
    let mut nonce = [0; 12];
    nonce[..8].copy_from_slice(&index.to_be_bytes());
    nonce[11] = u8::from(last);
    nonce.into()
}

fn undecryptable(path: &str) -> laravel::Error {
    laravel::abort_with(
        500,
        format!(
            "`{path}` doesn't decrypt with the organization's key: it was changed or cut short, written by a later laravel-organization, or written for another path or organization."
        ),
    )
}

#[cfg(test)]
mod tests {
    use laravel::crypt::Cipher;

    use super::*;

    /// A key of the organization's, as `organization_keys` keeps it once decrypted.
    const KEY: &str = "base64:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";

    fn encrypter(key: &str) -> Encrypter {
        Encrypter::new(key, Cipher::Aes256Gcm).unwrap()
    }

    /// `contents` sealed for organization 42 at `letters/1.pdf`, as the disk keeps them.
    async fn sealed(contents: &[u8]) -> Vec<u8> {
        sealed_in(contents, contents.len().max(1)).await
    }

    /// `contents` sealed as [`sealed`] does, given to `seal` `piece` bytes at a time.
    async fn sealed_in(contents: &[u8], piece: usize) -> Vec<u8> {
        let contents = in_pieces(contents, piece);
        let mut chunks =
            std::pin::pin!(seal(&encrypter(KEY), 42, "letters/1.pdf", contents).unwrap());
        let mut sealed = Vec::new();
        while let Some(chunk) = chunks.next().await {
            sealed.extend_from_slice(&chunk.unwrap());
        }
        sealed
    }

    /// `file` as a stream of `piece` bytes at a time, as a disk reads one, and an empty one
    /// before each, which a stream may give.
    fn in_pieces(file: &[u8], piece: usize) -> ByteStream {
        let pieces: Vec<laravel::Result<Bytes>> = file
            .chunks(piece)
            .flat_map(|piece| [Ok(Bytes::new()), Ok(Bytes::copy_from_slice(piece))])
            .collect();
        Box::pin(stream::iter(pieces))
    }

    /// `file` opened for `organization` at `path`, read from the disk `piece` bytes at a time.
    async fn opened(
        key: &str,
        file: &[u8],
        organization: i64,
        path: &str,
        piece: usize,
    ) -> laravel::Result<Vec<u8>> {
        let (head, rest) = head(in_pieces(file, piece)).await?;
        let mut chunks = std::pin::pin!(open(&encrypter(key), organization, path, head, rest)?);
        let mut contents = Vec::new();
        while let Some(chunk) = chunks.next().await {
            contents.extend_from_slice(&chunk?);
        }
        Ok(contents)
    }

    async fn opens(file: &[u8]) -> bool {
        opened(KEY, file, 42, "letters/1.pdf", 4096).await.is_ok()
    }

    fn contents(length: usize) -> Vec<u8> {
        (0..length).map(|i| (i % 251) as u8).collect()
    }

    #[tokio::test]
    async fn a_file_comes_back_whole_at_any_size_sealed_and_read_in_any_pieces() {
        for length in [0, 1, CHUNK - 1, CHUNK, CHUNK + 1, 2 * CHUNK, 3 * CHUNK + 5] {
            let contents = contents(length);
            let chunks = length.div_ceil(CHUNK).max(1);
            for piece in [7, 4096, CHUNK, CHUNK + TAG, 1 << 20] {
                let sealed = sealed_in(&contents, piece).await;
                assert_eq!(
                    sealed.len(),
                    HEADER + length + TAG * chunks,
                    "{length} {piece}"
                );
                let opened = opened(KEY, &sealed, 42, "letters/1.pdf", piece).await;
                assert!(
                    opened.is_ok_and(|opened| opened == contents),
                    "{length} {piece}"
                );
            }
        }
    }

    /// Sealing and opening read the file a chunk ahead at most, so neither holds it whole.
    #[tokio::test]
    async fn a_file_is_sealed_and_opened_a_chunk_at_a_time() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        // `file` in pieces of 4 KiB, counting what's been read of it...
        let counted = |file: Vec<u8>| {
            let read = Arc::new(AtomicUsize::new(0));
            let counter = read.clone();
            let pieces = in_pieces(&file, 4096).inspect(move |piece| {
                counter.fetch_add(piece.as_ref().map_or(0, Bytes::len), Ordering::SeqCst);
            });
            (pieces, read)
        };
        let contents = contents(10 * CHUNK);
        let (pieces, read) = counted(contents.clone());
        let mut sealing =
            std::pin::pin!(seal(&encrypter(KEY), 42, "letters/1.pdf", pieces).unwrap());
        let mut sealed = sealing.next().await.unwrap().unwrap().to_vec();
        sealed.extend_from_slice(&sealing.next().await.unwrap().unwrap());
        assert!(read.load(Ordering::SeqCst) <= CHUNK + 4096, "{read:?}");
        while let Some(chunk) = sealing.next().await {
            sealed.extend_from_slice(&chunk.unwrap());
        }

        let (pieces, read) = counted(sealed);
        let mut opening = decrypted(Box::pin(pieces), &encrypter(KEY), 42, "letters/1.pdf")
            .await
            .unwrap();
        assert_eq!(opening.next().await.unwrap().unwrap(), contents[..CHUNK]);
        assert!(
            read.load(Ordering::SeqCst) <= HEADER + CHUNK + TAG + 4096,
            "{read:?}"
        );
        let mut opened = contents[..CHUNK].to_vec();
        while let Some(chunk) = opening.next().await {
            opened.extend_from_slice(&chunk.unwrap());
        }
        assert_eq!(opened, contents);
    }

    #[tokio::test]
    async fn each_file_has_a_salt_and_so_a_key_of_its_own() {
        let (first, second) = (sealed(b"Dear parents").await, sealed(b"Dear parents").await);
        assert_ne!(
            first[MAGIC.len() + 1..HEADER],
            second[MAGIC.len() + 1..HEADER]
        );
        // ...so the same file encrypts apart, not only in its tags...
        let text = HEADER..first.len() - TAG;
        assert_ne!(first[text.clone()], second[text]);
    }

    #[tokio::test]
    async fn a_byte_changed_anywhere_fails() {
        let sealed = sealed(&contents(2 * CHUNK + 10)).await;
        // The header, the start and the tag of each chunk, and a byte every 4 KiB or so...
        let chunk_starts = (0..3).map(|chunk| HEADER + chunk * (CHUNK + TAG));
        let positions = (0..HEADER)
            .chain(
                chunk_starts
                    .clone()
                    .flat_map(|start| start..(start + 32).min(sealed.len())),
            )
            .chain(chunk_starts.flat_map(|start| {
                let end = (start + CHUNK + TAG).min(sealed.len());
                end - TAG..end
            }))
            .chain((HEADER..sealed.len()).step_by(4099));
        for position in positions {
            let mut changed = sealed.clone();
            changed[position] ^= 0x01;
            assert!(!opens(&changed).await, "byte {position}");
        }
    }

    #[tokio::test]
    async fn a_file_cut_short_added_to_or_reordered_fails() {
        let sealed = sealed(&contents(2 * CHUNK + 10)).await;
        let chunk = |index: usize| {
            let start = HEADER + index * (CHUNK + TAG);
            &sealed[start..(start + CHUNK + TAG).min(sealed.len())]
        };
        let header = &sealed[..HEADER];
        let another = self::sealed(&contents(2 * CHUNK + 10)).await;
        for (what, file) in [
            ("no last chunk", [header, chunk(0), chunk(1)].concat()),
            ("only the first", [header, chunk(0)].concat()),
            ("the header alone", header.to_vec()),
            ("a byte short", sealed[..sealed.len() - 1].to_vec()),
            ("a byte more", [&sealed[..], &[0]].concat()),
            ("a chunk more", [&sealed[..], chunk(0)].concat()),
            (
                "two swapped",
                [header, chunk(1), chunk(0), chunk(2)].concat(),
            ),
            ("another file's", [header, &another[HEADER..]].concat()),
            ("nothing", Vec::new()),
        ] {
            assert!(!opens(&file).await, "{what}");
        }
        assert!(opens(&sealed).await);
    }

    #[tokio::test]
    async fn a_file_opens_only_for_its_organization_at_its_path_with_its_key() {
        let sealed = sealed(b"Dear parents").await;
        let other = Encrypter::generate_key(Cipher::Aes256Gcm);
        for (key, organization, path) in [
            (KEY, 43, "letters/1.pdf"),
            (KEY, 42, "letters/2.pdf"),
            (KEY, 42, "letters/1.pdf/"),
            (other.as_str(), 42, "letters/1.pdf"),
        ] {
            let opened = opened(key, &sealed, organization, path, 4096).await;
            assert!(opened.is_err(), "{organization} {path}");
        }
        assert_eq!(bound("./letters//1.pdf"), "letters/1.pdf");
        // An export's path is bound as the directory's when it's there, else apart from them all...
        assert_eq!(
            bound_on_disk(42, "organizations/42/exports/a.zip"),
            "exports/a.zip"
        );
        assert_eq!(bound_on_disk(42, "exports/a.zip"), "/exports/a.zip");
        assert_eq!(
            bound_on_disk(42, "organizations/420/a.zip"),
            "/organizations/420/a.zip"
        );
    }

    /// A file sealed by the first version, which every later one still opens.
    #[tokio::test]
    async fn the_first_version_still_opens() {
        let sealed = hex::decode(
            "4c4f46494c4501bfbf47d316f1d6b9446743a0284a8baf664645708be1e5d4e6963e291ae2cf23943ddceaea9b9e6823d89dac7f156d50286f85b56de804689a748076",
        )
        .unwrap();
        let opened = opened(KEY, &sealed, 42, "letters/1.pdf", 4096).await;
        assert_eq!(opened.unwrap(), b"Dear parents");
    }
}
