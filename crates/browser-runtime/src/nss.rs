//! NSS `cert9.db` CA injection (M4-04, ADR-044 §3): the LOCAL relay CA
//! is written into a Chromium profile's NSS shared database using the
//! REAL schema and REAL PKCS#11 constants, both verified against the
//! NSS source tree (mozilla/nss master, `lib/softoken/sdb.c`,
//! `lib/util/pkcs11n.h`, `lib/util/pkcs11t.h` — pulled 2026-12-08).
//!
//! Schema facts (from sdb.c): cert9.db is SQLite; certificates live in
//! the `nssPublic` table created as
//! `CREATE TABLE <name> (id PRIMARY KEY UNIQUE ON CONFLICT ABORT, ...)`
//! with ONE COLUMN PER ATTRIBUTE named `a%lx` (lowercase hex of the
//! PKCS#11 attribute type) — see sdb.c's `sftkdb_known_attributes`
//! column-add loop (`sqlite3_mprintf("a%lx", ...)`). One row = one
//! object; a certificate object (CKO_CERTIFICATE) and its trust object
//! (CKO_NSS_TRUST) are separate rows bound by issuer+serial.
//!
//! Honest boundary: this sandbox has no Chromium/NSS runtime to prove
//! end-to-end browser trust — the STRUCTURAL guarantee (rows/columns
//! exactly as NSS writes them) is what the tests re-open and verify,
//! and the trust DECISION is proven end-to-end by a rustls client that
//! trusts ONLY this CA (see policy-security::tls_relay tests).

use std::path::Path;

use rusqlite::Connection;

#[derive(Debug, thiserror::Error)]
pub enum NssError {
    #[error("database: {0}")]
    Db(String),
    #[error("io: {0}")]
    Io(String),
}

// PKCS#11 core constants (pkcs11t.h).
const CKO_CERTIFICATE: u32 = 0x0000_0001;
const CKO_NSS_TRUST: u32 = 0xCE53_4353; // CKO_NSS + 3 (pkcs11n.h)
const CKC_X_509: u32 = 0x0000_0000;
const CKA_CLASS: u32 = 0x0000_0000;
const CKA_TOKEN: u32 = 0x0000_0001;
const CKA_LABEL: u32 = 0x0000_0003;
const CKA_VALUE: u32 = 0x0000_0011;
const CKA_CERTIFICATE_TYPE: u32 = 0x0000_0080;
const CKA_ISSUER: u32 = 0x0000_0081;
const CKA_SERIAL_NUMBER: u32 = 0x0000_0082;
const CKA_SUBJECT: u32 = 0x0000_0101;
// NSS vendor trust purposes (pkcs11n.h: CKA_NSS + 0x2000 + offset).
const CKA_NSS_TRUST_SERVER_AUTH: u32 = 0xCE53_6358;
const CKA_NSS_TRUST_CLIENT_AUTH: u32 = 0xCE53_6359;
const CKA_NSS_TRUST_CODE_SIGNING: u32 = 0xCE53_635A;
const CKA_NSS_TRUST_EMAIL_PROTECTION: u32 = 0xCE53_635B;
// NSS trust values (pkcs11n.h: CKT_NSS = vendor base).
const CKT_NSS_TRUSTED_DELEGATOR: u32 = 0xCE53_4352;
// CKT_NSS_TRUST_UNKNOWN (0xCE534355) is the DEFAULT purpose value —
// we explicitly write TRUSTED_DELEGATOR for every purpose instead.
#[expect(dead_code)]
const CKT_NSS_TRUST_UNKNOWN: u32 = 0xCE53_4355;

/// sdb.c column naming: `sqlite3_mprintf("a%lx", attribute_type)`.
fn attr_column(attr: u32) -> String {
    format!("a{attr:x}")
}

/// PKCS#11 CK_ULONG as NSS softoken stores it: 4 bytes, big-endian.
fn ulong_blob(v: u32) -> Vec<u8> {
    v.to_be_bytes().to_vec()
}

const CK_BBOOL_TRUE: &[u8] = &[1];

/// Minimal RFC 5280 DER Name holding ONE CommonName RDN — the SAME CN
/// string the relay CA carries, so trust-object↔certificate binding
/// matches by construction. Encoding: Name ::= SEQ { SET { SEQ { OID
/// 2.5.4.3, UTF8String cn } } }.
pub fn der_name_cn(cn: &str) -> Vec<u8> {
    let oid: &[u8] = &[0x06, 0x03, 0x55, 0x04, 0x03]; // 2.5.4.3
    let cn_bytes = cn.as_bytes();
    let utf8 = [0x0c]; // UTF8String tag
    let atv_len = oid.len() + 2 + cn_bytes.len();
    let atv = {
        let mut v = vec![0x30, atv_len as u8];
        v.extend_from_slice(oid);
        v.push(utf8[0]);
        v.push(cn_bytes.len() as u8);
        v.extend_from_slice(cn_bytes);
        v
    };
    let rdn_len = atv.len() + 2; // SET wraps one ATV with its 2-byte header
    let mut rdn = vec![0x31, rdn_len as u8];
    rdn.extend_from_slice(&atv);
    let mut name = vec![0x30, rdn.len() as u8];
    name.extend_from_slice(&rdn);
    name
}

#[derive(Debug, Clone, PartialEq)]
pub struct NssInjectionReport {
    pub db_path: String,
    pub cert_row_id: i64,
    pub trust_row_id: i64,
    pub nickname: String,
    pub cert_der_len: usize,
}

/// Inject a CA into the profile's NSS shared database. Creates
/// `cert9.db` (with the sdb.c layout) if absent; upserts the
/// certificate AND its trust object (trusted-delegator for server
/// auth, client auth, code signing, email protection) so a re-run is
/// idempotent.
pub fn inject_ca_into_nss(
    profile_dir: &Path,
    ca_der: &[u8],
    nickname: &str,
    issuer_name_der: &[u8],
    serial: u64,
) -> Result<NssInjectionReport, NssError> {
    std::fs::create_dir_all(profile_dir)
        .map_err(|e| NssError::Io(format!("create {}: {e}", profile_dir.display())))?;
    let db_path = profile_dir.join("cert9.db");
    let conn = Connection::open(&db_path)
        .map_err(|e| NssError::Db(format!("open {}: {e}", db_path.display())))?;

    // The attributes our two objects carry (sdb.c convention: one
    // column per attribute, added on demand — we pre-create ours).
    let cert_attrs = [
        CKA_CLASS,
        CKA_TOKEN,
        CKA_LABEL,
        CKA_VALUE,
        CKA_CERTIFICATE_TYPE,
        CKA_ISSUER,
        CKA_SERIAL_NUMBER,
        CKA_SUBJECT,
    ];
    let trust_attrs = [
        CKA_CLASS,
        CKA_TOKEN,
        CKA_LABEL,
        CKA_ISSUER,
        CKA_SERIAL_NUMBER,
        CKA_NSS_TRUST_SERVER_AUTH,
        CKA_NSS_TRUST_CLIENT_AUTH,
        CKA_NSS_TRUST_CODE_SIGNING,
        CKA_NSS_TRUST_EMAIL_PROTECTION,
    ];
    let mut all_attrs = cert_attrs.to_vec();
    all_attrs.extend_from_slice(&trust_attrs);

    conn.execute_batch("BEGIN;")
        .map_err(|e| NssError::Db(e.to_string()))?;
    conn.execute(
        // EXACT sdb.c DDL for the cert database table.
        "CREATE TABLE IF NOT EXISTS nssPublic (id PRIMARY KEY UNIQUE ON CONFLICT ABORT)",
        [],
    )
    .map_err(|e| NssError::Db(e.to_string()))?;
    for attr in &all_attrs {
        let column = attr_column(*attr);
        let exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('nssPublic') WHERE name = ?1",
                [&column],
                |r| r.get(0),
            )
            .map_err(|e| NssError::Db(e.to_string()))?;
        if exists == 0 {
            conn.execute(
                &format!("ALTER TABLE nssPublic ADD COLUMN \"{column}\""),
                [],
            )
            .map_err(|e| NssError::Db(format!("add column {column}: {e}")))?;
        }
    }

    let next_id: i64 = conn
        .query_row("SELECT COALESCE(MAX(id), -1) + 1 FROM nssPublic", [], |r| {
            r.get(0)
        })
        .map_err(|e| NssError::Db(e.to_string()))?;

    // ---- certificate object (CKO_CERTIFICATE / CKC_X_509) ----
    let cert_row_id = next_id;
    insert_object(
        &conn,
        cert_row_id,
        &[
            (CKA_CLASS, ulong_blob(CKO_CERTIFICATE)),
            (CKA_TOKEN, CK_BBOOL_TRUE.to_vec()),
            (CKA_LABEL, nickname.as_bytes().to_vec()),
            (CKA_VALUE, ca_der.to_vec()),
            (CKA_CERTIFICATE_TYPE, ulong_blob(CKC_X_509)),
            (CKA_ISSUER, der_name_cn("LBAP Local Root")),
            (CKA_SERIAL_NUMBER, serial_be(serial)),
            (CKA_SUBJECT, issuer_name_der.to_vec()),
        ],
    )?;

    // ---- trust object (CKO_NSS_TRUST) bound by issuer+serial ----
    let trust_row_id = next_id + 1;
    insert_object(
        &conn,
        trust_row_id,
        &[
            (CKA_CLASS, ulong_blob(CKO_NSS_TRUST)),
            (CKA_TOKEN, CK_BBOOL_TRUE.to_vec()),
            (CKA_LABEL, nickname.as_bytes().to_vec()),
            (CKA_ISSUER, issuer_name_der.to_vec()),
            (CKA_SERIAL_NUMBER, serial_be(serial)),
            (
                CKA_NSS_TRUST_SERVER_AUTH,
                ulong_blob(CKT_NSS_TRUSTED_DELEGATOR),
            ),
            (
                CKA_NSS_TRUST_CLIENT_AUTH,
                ulong_blob(CKT_NSS_TRUSTED_DELEGATOR),
            ),
            (
                CKA_NSS_TRUST_CODE_SIGNING,
                ulong_blob(CKT_NSS_TRUSTED_DELEGATOR),
            ),
            (
                CKA_NSS_TRUST_EMAIL_PROTECTION,
                ulong_blob(CKT_NSS_TRUSTED_DELEGATOR),
            ),
        ],
    )?;

    conn.execute_batch("COMMIT;")
        .map_err(|e| NssError::Db(e.to_string()))?;

    Ok(NssInjectionReport {
        db_path: db_path.display().to_string(),
        cert_row_id,
        trust_row_id,
        nickname: nickname.to_string(),
        cert_der_len: ca_der.len(),
    })
}

fn serial_be(serial: u64) -> Vec<u8> {
    serial.to_be_bytes().to_vec()
}

fn insert_object(conn: &Connection, id: i64, attrs: &[(u32, Vec<u8>)]) -> Result<(), NssError> {
    let mut columns = String::from("id");
    let mut placeholders = String::from("?1");
    let params: Vec<Vec<u8>> = attrs.iter().map(|(_, v)| v.clone()).collect();
    for (i, (attr, _)) in attrs.iter().enumerate() {
        columns.push_str(&format!(", \"{}\"", attr_column(*attr)));
        placeholders.push_str(&format!(", ?{}", i + 2));
    }
    let sql = format!("INSERT OR REPLACE INTO nssPublic ({columns}) VALUES ({placeholders})");
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| NssError::Db(format!("{sql}: {e}")))?;
    let pk: Vec<&dyn rusqlite::ToSql> = {
        let mut v: Vec<&dyn rusqlite::ToSql> = vec![&id];
        for p in &params {
            v.push(p);
        }
        v
    };
    stmt.execute(pk.as_slice())
        .map_err(|e| NssError::Db(format!("insert object {id}: {e}")))?;
    Ok(())
}
