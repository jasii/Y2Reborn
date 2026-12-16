//! Cast DeviceAuthMessage. See Google Open Screen cast/sender/channel/cast_auth_util.cc.
//! roots.pem contains only Cast Root CA and Eureka Root CA, from Google's
//! cast/common/certificate/{cast_root_ca_cert_der,eureka_root_ca_der}-inc.h.
use super::{
    connection::{Connection, Error},
    messages::{RECEIVER, SENDER},
    proto::{put_bytes, CastMessage, Payload, Reader},
};
use openssl::{
    asn1::Asn1Time,
    hash::MessageDigest,
    pkey::Id,
    sign::Verifier,
    stack::Stack,
    x509::{store::X509StoreBuilder, X509StoreContext, X509},
};
use std::time::Instant;

pub(super) const NS: &str = "urn:x-cast:com.google.cast.tp.deviceauth";
const INVALID: Error = Error::Protocol("Cast receiver authentication failed");

fn challenge(nonce: &[u8]) -> CastMessage {
    let mut data = Vec::new();
    put_bytes(&mut data, 2, nonce);
    data.extend([24, 1]); // SHA-256
    let mut body = Vec::new();
    put_bytes(&mut body, 1, &data);
    CastMessage {
        source: SENDER.into(),
        destination: RECEIVER.into(),
        namespace: NS.into(),
        payload: Payload::Binary(body),
    }
}

pub(super) fn authenticate(
    conn: &mut Connection,
    peer: &X509,
    deadline: Instant,
) -> Result<(), Error> {
    let mut nonce = [0; 16];
    openssl::rand::rand_bytes(&mut nonce).map_err(|_| INVALID)?;
    conn.send(&challenge(&nonce))?;
    loop {
        let left = deadline
            .checked_duration_since(Instant::now())
            .ok_or(INVALID)?;
        let Some(reply) = conn.receive(left)? else {
            continue;
        };
        if reply.namespace != NS || reply.source != RECEIVER || reply.destination != SENDER {
            return Err(INVALID);
        }
        let Payload::Binary(body) = reply.payload else {
            return Err(INVALID);
        };
        return verify(&body, &nonce, peer);
    }
}

#[derive(Default)]
struct Proof<'a> {
    signature: Option<&'a [u8]>,
    leaf: Option<&'a [u8]>,
    intermediates: Vec<&'a [u8]>,
    nonce: Option<&'a [u8]>,
    hash: Option<u64>,
}

fn proof(body: &[u8]) -> Result<Proof<'_>, Error> {
    let mut outer = Reader::new(body);
    if outer.varint()? != 18 {
        return Err(INVALID);
    }
    let mut fields = Reader::new(outer.slice()?);
    if outer.more() {
        return Err(INVALID);
    }
    let mut p = Proof::default();
    while fields.more() {
        match fields.varint()? {
            10 if p.signature.is_none() => p.signature = Some(fields.slice()?),
            18 if p.leaf.is_none() => p.leaf = Some(fields.slice()?),
            26 if p.intermediates.len() < 8 => p.intermediates.push(fields.slice()?),
            32 if fields.varint()? == 1 => {} // RSA PKCS#1 v1.5
            42 if p.nonce.is_none() => p.nonce = Some(fields.slice()?),
            48 if p.hash.is_none() => p.hash = Some(fields.varint()?),
            58 => {
                fields.slice()?;
            } // optional Cast revocation bundle
            _ => return Err(INVALID),
        }
    }
    Ok(p)
}

fn verify(body: &[u8], nonce: &[u8], peer: &X509) -> Result<(), Error> {
    let p = proof(body)?;
    if p.nonce != Some(nonce) || p.hash != Some(1) {
        return Err(INVALID);
    }
    let ok = || -> Result<bool, openssl::error::ErrorStack> {
        let now = Asn1Time::days_from_now(0)?;
        let limit = Asn1Time::days_from_now(4)?;
        if peer.not_before() > now.as_ref()
            || peer.not_after() < now.as_ref()
            || peer.not_after() > limit.as_ref()
        {
            return Ok(false);
        }
        let leaf = X509::from_der(p.leaf.unwrap_or_default())?;
        let mut chain = Stack::new()?;
        for der in p.intermediates {
            chain.push(X509::from_der(der)?)?;
        }
        let mut store = X509StoreBuilder::new()?;
        for root in X509::stack_from_pem(include_bytes!("roots.pem"))? {
            store.add_cert(root)?;
        }
        #[cfg(test)]
        store.add_cert(super::fake_receiver_tests::identity().1.clone())?;
        let mut context = X509StoreContext::new()?;
        if !context.init(&store.build(), &leaf, &chain, |c| c.verify_cert())? {
            return Ok(false);
        }
        let key = leaf.public_key()?;
        if key.id() != Id::RSA || key.bits() < 2048 {
            return Ok(false);
        }
        let mut verifier = Verifier::new(MessageDigest::sha256(), &key)?;
        verifier.update(nonce)?;
        verifier.update(&peer.to_der()?)?;
        verifier.verify(p.signature.unwrap_or_default())
    };
    if ok().unwrap_or(false) {
        Ok(())
    } else {
        Err(INVALID)
    }
}

#[test]
fn proof_binds_nonce_and_tls_certificate() -> Result<(), Error> {
    use super::fake_receiver_tests::{identity, signed};
    let peer = &identity().1;
    let nonce = [1; 16];
    let body = signed(&nonce, &peer.to_der().map_err(|_| INVALID)?);
    verify(&body, &nonce, peer)?;
    assert!(verify(&body, &[2; 16], peer).is_err());
    assert!(verify(&signed(&nonce, b"wrong certificate"), &nonce, peer).is_err());
    assert!(verify(&body[..body.len() - 1], &nonce, peer).is_err());
    Ok(())
}
