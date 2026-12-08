//! SRP-6a, the password proof of HomeKit pairing (and RFC 5054): the receiver holds a verifier
//! of the pairing code, the sender proves it knows the code without sending it, and both end up
//! with a session key.
//!
//! With group `N`, generator `g` and hash `H`, user `I` and password `P`:
//! `k = H(N | PAD(g))`, `x = H(salt | H(I ":" P))`, `A = g^a`, `u = H(PAD(A) | PAD(B))`,
//! `S = (B - k g^x)^(a + u x) mod N`, `K = H(S)`,
//! `M1 = H(H(N) xor H(g) | H(I) | salt | A | B | K)`, `M2 = H(A | M1 | K)`.
//! `PAD` fills a number with leading zeros to the length of `N`; the other numbers go as the
//! shortest big-endian bytes.

use openssl::{
    bn::{BigNum, BigNumContext, BigNumRef},
    hash::{hash, MessageDigest},
};

fn text(error: impl std::fmt::Display) -> String {
    format!("encryption: {error}")
}

/// The group: its prime and generator.
pub struct Group {
    n: BigNum,
    g: BigNum,
    /// The prime's length in bytes.
    len: usize,
}

impl Group {
    /// The 3072-bit group of RFC 5054 and HomeKit (the prime of RFC 3526 group 15), generator 5.
    pub fn homekit() -> Result<Group, String> {
        let n = BigNum::get_rfc3526_prime_3072().map_err(text)?;
        Group::new(n, BigNum::from_u32(5).map_err(text)?)
    }

    pub fn new(n: BigNum, g: BigNum) -> Result<Group, String> {
        let len = n.num_bytes() as usize;
        Ok(Group { n, g, len })
    }

    fn pad(&self, number: &BigNumRef) -> Result<Vec<u8>, String> {
        number.to_vec_padded(self.len as i32).map_err(text)
    }
}

fn digest_of(md: MessageDigest, parts: &[&[u8]]) -> Result<Vec<u8>, String> {
    let mut data = Vec::new();
    for part in parts {
        data.extend_from_slice(part);
    }
    hash(md, &data).map(|d| d.to_vec()).map_err(text)
}

fn number(bytes: &[u8]) -> Result<BigNum, String> {
    BigNum::from_slice(bytes).map_err(text)
}

/// `k = H(N | PAD(g))`.
pub fn multiplier(group: &Group, md: MessageDigest) -> Result<Vec<u8>, String> {
    digest_of(md, &[&group.n.to_vec(), &group.pad(&group.g)?])
}

/// `x = H(salt | H(I ":" P))`.
pub fn private_value(
    md: MessageDigest,
    salt: &[u8],
    user: &str,
    password: &str,
) -> Result<Vec<u8>, String> {
    let inner = digest_of(md, &[user.as_bytes(), b":", password.as_bytes()])?;
    digest_of(md, &[salt, &inner])
}

/// `u = H(PAD(A) | PAD(B))`.
pub fn scrambler(
    group: &Group,
    md: MessageDigest,
    a_pub: &BigNumRef,
    b_pub: &BigNumRef,
) -> Result<Vec<u8>, String> {
    digest_of(md, &[&group.pad(a_pub)?, &group.pad(b_pub)?])
}

/// What the sender needs to finish after the receiver's first answer.
pub struct Proof {
    /// `M1`, sent to the receiver.
    pub client: Vec<u8>,
    /// `M2`, what the receiver must answer with.
    pub server: Vec<u8>,
    /// `K`, the session key.
    pub key: Vec<u8>,
}

/// The sender's side of one run.
pub struct Client {
    group: Group,
    md: MessageDigest,
    user: String,
    password: String,
    a: BigNum,
    a_pub: BigNum,
}

impl Client {
    /// Start with the private value `a` (random bytes; fixed in tests).
    pub fn new(
        group: Group,
        md: MessageDigest,
        user: &str,
        password: &str,
        a: &[u8],
    ) -> Result<Client, String> {
        let a = number(a)?;
        let mut ctx = BigNumContext::new().map_err(text)?;
        let mut a_pub = BigNum::new().map_err(text)?;
        a_pub
            .mod_exp(&group.g, &a, &group.n, &mut ctx)
            .map_err(text)?;
        Ok(Client {
            group,
            md,
            user: user.to_owned(),
            password: password.to_owned(),
            a,
            a_pub,
        })
    }

    /// `A`, sent to the receiver.
    pub fn public(&self) -> Vec<u8> {
        self.a_pub.to_vec()
    }

    /// The premaster secret `S` for the receiver's `salt` and `B`.
    pub fn premaster(&self, salt: &[u8], b_pub: &[u8]) -> Result<Vec<u8>, String> {
        let group = &self.group;
        let b = number(b_pub)?;
        let mut ctx = BigNumContext::new().map_err(text)?;
        let mut zero_check = BigNum::new().map_err(text)?;
        zero_check.nnmod(&b, &group.n, &mut ctx).map_err(text)?;
        if zero_check.num_bits() == 0 {
            return Err("the receiver's SRP value is not valid".into());
        }
        let k = number(&multiplier(group, self.md)?)?;
        let x = number(&private_value(self.md, salt, &self.user, &self.password)?)?;
        let u = number(&scrambler(group, self.md, &self.a_pub, &b)?)?;
        // A zero scrambler would make the secret independent of our password.
        if u.num_bits() == 0 {
            return Err("the SRP scrambler is not valid".into());
        }
        // base = B - k * g^x mod N
        let mut gx = BigNum::new().map_err(text)?;
        gx.mod_exp(&group.g, &x, &group.n, &mut ctx).map_err(text)?;
        let mut kgx = BigNum::new().map_err(text)?;
        kgx.mod_mul(&k, &gx, &group.n, &mut ctx).map_err(text)?;
        let mut base = BigNum::new().map_err(text)?;
        base.mod_sub(&b, &kgx, &group.n, &mut ctx).map_err(text)?;
        // exponent = a + u * x
        let mut ux = BigNum::new().map_err(text)?;
        ux.checked_mul(&u, &x, &mut ctx).map_err(text)?;
        let mut exponent = BigNum::new().map_err(text)?;
        exponent.checked_add(&self.a, &ux).map_err(text)?;
        let mut s = BigNum::new().map_err(text)?;
        s.mod_exp(&base, &exponent, &group.n, &mut ctx)
            .map_err(text)?;
        Ok(s.to_vec())
    }

    /// The proofs and the session key for the receiver's `salt` and `B`.
    pub fn proof(&self, salt: &[u8], b_pub: &[u8]) -> Result<Proof, String> {
        let md = self.md;
        let key = digest_of(md, &[&self.premaster(salt, b_pub)?])?;
        let h_n = digest_of(md, &[&self.group.n.to_vec()])?;
        let h_g = digest_of(md, &[&self.group.g.to_vec()])?;
        let mixed: Vec<u8> = h_n.iter().zip(&h_g).map(|(n, g)| n ^ g).collect();
        let h_user = digest_of(md, &[self.user.as_bytes()])?;
        let b = number(b_pub)?.to_vec();
        let a = self.a_pub.to_vec();
        let client = digest_of(md, &[&mixed, &h_user, salt, &a, &b, &key])?;
        let server = digest_of(md, &[&a, &client, &key])?;
        Ok(Proof {
            client,
            server,
            key,
        })
    }
}

/// The receiver's side, for tests: a verifier of the password and the answer to the sender.
#[cfg(test)]
pub struct Server {
    group: Group,
    md: MessageDigest,
    verifier: BigNum,
    b: BigNum,
    b_pub: BigNum,
}

/// What a test server expects: `M1`, `M2` and the session key.
#[cfg(test)]
type Expected = (Vec<u8>, Vec<u8>, Vec<u8>);

#[cfg(test)]
impl Server {
    pub fn new(
        group: Group,
        md: MessageDigest,
        user: &str,
        password: &str,
        salt: &[u8],
        b: &[u8],
    ) -> Result<Server, String> {
        let mut ctx = BigNumContext::new().map_err(text)?;
        let x = number(&private_value(md, salt, user, password)?)?;
        let mut verifier = BigNum::new().map_err(text)?;
        verifier
            .mod_exp(&group.g, &x, &group.n, &mut ctx)
            .map_err(text)?;
        let b = number(b)?;
        let k = number(&multiplier(&group, md)?)?;
        // B = k v + g^b mod N
        let mut kv = BigNum::new().map_err(text)?;
        kv.mod_mul(&k, &verifier, &group.n, &mut ctx)
            .map_err(text)?;
        let mut gb = BigNum::new().map_err(text)?;
        gb.mod_exp(&group.g, &b, &group.n, &mut ctx).map_err(text)?;
        let mut b_pub = BigNum::new().map_err(text)?;
        b_pub.mod_add(&kv, &gb, &group.n, &mut ctx).map_err(text)?;
        Ok(Server {
            group,
            md,
            verifier,
            b,
            b_pub,
        })
    }

    pub fn public(&self) -> Vec<u8> {
        self.b_pub.to_vec()
    }

    pub fn verifier(&self) -> Vec<u8> {
        self.verifier.to_vec()
    }

    /// `S = (A v^u)^b mod N`.
    pub fn premaster(&self, a_pub: &[u8]) -> Result<Vec<u8>, String> {
        let a = number(a_pub)?;
        let mut ctx = BigNumContext::new().map_err(text)?;
        let u = number(&scrambler(&self.group, self.md, &a, &self.b_pub)?)?;
        let mut vu = BigNum::new().map_err(text)?;
        vu.mod_exp(&self.verifier, &u, &self.group.n, &mut ctx)
            .map_err(text)?;
        let mut base = BigNum::new().map_err(text)?;
        base.mod_mul(&a, &vu, &self.group.n, &mut ctx)
            .map_err(text)?;
        let mut s = BigNum::new().map_err(text)?;
        s.mod_exp(&base, &self.b, &self.group.n, &mut ctx)
            .map_err(text)?;
        Ok(s.to_vec())
    }

    /// `M1` the sender should have sent, and the session key, for `A`.
    pub fn expected(&self, user: &str, salt: &[u8], a_pub: &[u8]) -> Result<Expected, String> {
        let md = self.md;
        let key = digest_of(md, &[&self.premaster(a_pub)?])?;
        let h_n = digest_of(md, &[&self.group.n.to_vec()])?;
        let h_g = digest_of(md, &[&self.group.g.to_vec()])?;
        let mixed: Vec<u8> = h_n.iter().zip(&h_g).map(|(n, g)| n ^ g).collect();
        let h_user = digest_of(md, &[user.as_bytes()])?;
        let a = number(a_pub)?.to_vec();
        let b = self.b_pub.to_vec();
        let m1 = digest_of(md, &[&mixed, &h_user, salt, &a, &b, &key])?;
        let m2 = digest_of(md, &[&a, &m1, &key])?;
        Ok((m1, m2, key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(text: &str) -> Vec<u8> {
        let clean: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        (0..clean.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&clean[i..i + 2], 16).unwrap())
            .collect()
    }

    /// The 1024-bit group of RFC 5054 appendix A.
    fn rfc5054_1024() -> Group {
        let n = number(&unhex(
            "EEAF0AB9ADB38DD69C33F80AFA8FC5E86072618775FF3C0B9EA2314C9C256576D674DF7496EA81D3\
             383B4813D692C6E0E0D5D8E250B98BE48E495C1D6089DAD15DC7D7B46154D6B6CE8EF4AD69B15D49\
             82559B297BCF1885C529F566660E57EC68EDBC3C05726CC02FD4CBF4976EAA9AFD5138FE8376435B\
             9FC61D2FC0EB06E3",
        ))
        .unwrap();
        Group::new(n, BigNum::from_u32(2).unwrap()).unwrap()
    }

    fn prime(n: &BigNumRef) -> bool {
        let mut ctx = BigNumContext::new().unwrap();
        n.is_prime(40, &mut ctx).unwrap()
    }

    #[test]
    fn the_groups_are_safe_primes() {
        for group in [rfc5054_1024(), Group::homekit().unwrap()] {
            assert!(prime(&group.n));
            // N = 2q + 1 with q prime.
            let mut q = BigNum::new().unwrap();
            q.rshift1(&group.n).unwrap();
            assert!(prime(&q));
            let mut again = BigNum::new().unwrap();
            again.lshift1(&q).unwrap();
            let one = BigNum::from_u32(1).unwrap();
            let mut sum = BigNum::new().unwrap();
            sum.checked_add(&again, &one).unwrap();
            assert_eq!(sum, group.n);
        }
        assert_eq!(Group::homekit().unwrap().len, 384);
    }

    /// RFC 5054 appendix B: the test vector (SHA-1, the 1024-bit group, "alice"/"password123").
    #[test]
    fn rfc_5054_appendix_b_vector() {
        let md = MessageDigest::sha1();
        let group = rfc5054_1024();
        let salt = unhex("BEB25379D1A8581EB5A727673A2441EE");
        let k = multiplier(&group, md).unwrap();
        assert_eq!(k, unhex("7556AA045AEF2CDD07ABAF0F665C3E818913186F"));
        let x = private_value(md, &salt, "alice", "password123").unwrap();
        assert_eq!(x, unhex("94B7555AABE9127CC58CCF4993DB6CF84D16C124"));

        let a = unhex("60975527035CF2AD1989806F0407210BC81EDC04E2762A56AFD529DDDA2D4393");
        let b = unhex("E487CB59D31AC550471E81F00F6928E01DDA08E974A004F49E61F5D105284D20");
        let client = Client::new(rfc5054_1024(), md, "alice", "password123", &a).unwrap();
        let server = Server::new(rfc5054_1024(), md, "alice", "password123", &salt, &b).unwrap();
        let premaster = unhex(
            "B0DC82BABCF30674AE450C0287745E7990A3381F63B387AAF271A10D233861E359B48220\
             F7C4693C9AE12B0A6F67809F0876E2D013800D6C41BB59B6D5979B5C00A172B4A2A5903A\
             0BDCAF8A709585EB2AFAFA8F3499B200210DCC1F10EB33943CD67FC88A2F39A4BE5BEC4E\
             C0A3212DC346D7E474B29EDE8A469FFECA686E5A",
        );
        assert_eq!(
            client.premaster(&salt, &server.public()).unwrap(),
            premaster
        );
        assert_eq!(server.premaster(&client.public()).unwrap(), premaster);
    }

    #[test]
    fn a_client_and_a_server_with_the_pairing_code_agree_on_everything() {
        let md = MessageDigest::sha512();
        let salt = [7u8; 16];
        let a = [3u8; 32];
        let b = [5u8; 32];
        let client = Client::new(Group::homekit().unwrap(), md, "Pair-Setup", "3939", &a).unwrap();
        let server = Server::new(
            Group::homekit().unwrap(),
            md,
            "Pair-Setup",
            "3939",
            &salt,
            &b,
        )
        .unwrap();
        let proof = client.proof(&salt, &server.public()).unwrap();
        let (m1, m2, key) = server
            .expected("Pair-Setup", &salt, &client.public())
            .unwrap();
        assert_eq!(proof.client, m1);
        assert_eq!(proof.server, m2);
        assert_eq!(proof.key, key);
        assert_eq!(key.len(), 64);
    }

    #[test]
    fn a_wrong_code_gives_a_different_proof() {
        let md = MessageDigest::sha512();
        let salt = [1u8; 16];
        let server = Server::new(
            Group::homekit().unwrap(),
            md,
            "Pair-Setup",
            "3939",
            &salt,
            &[9u8; 32],
        )
        .unwrap();
        let client = Client::new(
            Group::homekit().unwrap(),
            md,
            "Pair-Setup",
            "1234",
            &[2u8; 32],
        )
        .unwrap();
        let proof = client.proof(&salt, &server.public()).unwrap();
        let (m1, _, _) = server
            .expected("Pair-Setup", &salt, &client.public())
            .unwrap();
        assert_ne!(proof.client, m1);
    }

    #[test]
    fn a_zero_public_value_is_refused() {
        let client = Client::new(
            Group::homekit().unwrap(),
            MessageDigest::sha512(),
            "Pair-Setup",
            "3939",
            &[2u8; 32],
        )
        .unwrap();
        assert!(client.proof(&[0; 16], &[0]).is_err());
        let n = Group::homekit().unwrap().n.to_vec();
        assert!(client.proof(&[0; 16], &n).is_err());
    }
}
