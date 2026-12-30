use std::path::Path;

use color_eyre::eyre::{Result, ensure, eyre};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{PROTOCOL, directory, platform::Stream};

pub(super) struct Key([u8; 32]);

impl Key {
    pub(super) fn create(root: &Path) -> Result<Self> {
        let key = Self(rand::random());
        kraai_io::fs::atomic_replace_private_unsynced(&directory(root).join("key"), &key.0)?;
        Ok(key)
    }

    async fn load(root: &Path) -> Result<Self> {
        let file = tokio::fs::File::open(directory(root).join("key")).await?;
        let bytes = kraai_io::read::read_bounded_async(file, 32).await?;
        Ok(Self(
            bytes
                .try_into()
                .map_err(|_bytes| eyre!("Invalid runtime key length"))?,
        ))
    }

    fn proof(&self, side: &[u8], client: &[u8; 32], server: &[u8; 32]) -> Result<Hmac<Sha256>> {
        Ok(Hmac::new_from_slice(&self.0)
            .map_err(|_error| eyre!("Invalid runtime key"))?
            .chain_update(side)
            .chain_update(PROTOCOL.to_be_bytes())
            .chain_update(client)
            .chain_update(server))
    }

    pub(super) async fn authenticate(&self, stream: &mut Stream) -> Result<()> {
        stream.write_u32(PROTOCOL).await?;
        let server: [u8; 32] = rand::random();
        stream.write_all(&server).await?;
        let mut client = [0; 32];
        stream.read_exact(&mut client).await?;
        let mut proof = [0; 32];
        stream.read_exact(&mut proof).await?;
        self.proof(b"client", &client, &server)?
            .verify_slice(&proof)
            .map_err(|_error| eyre!("Invalid runtime client"))?;
        stream
            .write_all(
                &self
                    .proof(b"server", &client, &server)?
                    .finalize()
                    .into_bytes(),
            )
            .await?;
        Ok(())
    }
}

pub(super) async fn authenticate(root: &Path, stream: &mut Stream) -> Result<()> {
    let version = stream.read_u32().await?;
    ensure!(
        version == PROTOCOL,
        "Incompatible Kraai server protocol {version}, expected {PROTOCOL}. Finish active turns, then close all Kraai clients and restart with the same version."
    );
    let key = Key::load(root).await?;
    let mut server = [0; 32];
    stream.read_exact(&mut server).await?;
    let client: [u8; 32] = rand::random();
    stream.write_all(&client).await?;
    stream
        .write_all(
            &key.proof(b"client", &client, &server)?
                .finalize()
                .into_bytes(),
        )
        .await?;
    let mut proof = [0; 32];
    stream.read_exact(&mut proof).await?;
    key.proof(b"server", &client, &server)?
        .verify_slice(&proof)
        .map_err(|_error| eyre!("Invalid runtime server"))
}

#[cfg(test)]
mod tests;
