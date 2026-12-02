// Ported from SQLx: sqlx-mysql/src/protocol/connect/auth_switch.rs

use bytes::BytesMut;
use bytes::{Buf, Bytes};

use crate::mysql::error::Error;
use crate::mysql::io::ProtocolEncode;
use crate::mysql::io::{BufExt, ProtocolDecode};
use crate::mysql::protocol::Capabilities;
use crate::mysql::protocol::auth::AuthPlugin;

// https://dev.mysql.com/doc/dev/mysql-server/8.0.12/page_protocol_connection_phase_packets_protocol_auth_switch_request.html

#[derive(Debug)]
pub struct AuthSwitchRequest {
    pub plugin: AuthPlugin,
    pub data: Bytes,
}

impl ProtocolDecode<'_, bool> for AuthSwitchRequest {
    fn decode_with(mut buf: Bytes, enable_cleartext_plugin: bool) -> Result<Self, Error> {
        let header = buf.get_u8();
        if header != 0xfe {
            return Err(err_protocol!("expected 0xfe (AUTH_SWITCH) but found 0x{:x}", header));
        }

        let plugin = buf.get_str_nul()?.parse()?;

        if matches!(plugin, AuthPlugin::MySqlClearPassword) && !enable_cleartext_plugin {
            return Err(err_protocol!("mysql_cleartext_plugin disabled"));
        }

        if matches!(plugin, AuthPlugin::MySqlClearPassword) && buf.is_empty() {
            // Contrary to the MySQL protocol, AWS Aurora with IAM sends
            // no data. That is fine because the mysql_clear_password says to
            // ignore any data sent.
            // See: https://dev.mysql.com/doc/dev/mysql-server/latest/page_protocol_connection_phase_authentication_methods_clear_text_password.html
            return Ok(Self {
                plugin,
                data: Bytes::new(),
            });
        }

        // MariaDB's elliptic-curve plugins send a 32-byte nonce, with or without a terminator.
        if matches!(plugin, AuthPlugin::Ed25519 | AuthPlugin::Parsec) {
            if buf.len() == 33 && buf.last() == Some(&0) {
                buf.truncate(32);
            }
            if buf.len() != 32 {
                return Err(err_protocol!("expected a 32-byte nonce but found {} bytes", buf.len()));
            }
            return Ok(Self { plugin, data: buf });
        }

        // See: https://github.com/mysql/mysql-server/blob/ea7d2e2d16ac03afdd9cb72a972a95981107bf51/sql/auth/sha2_password.cc#L942
        if buf.len() != 21 {
            return Err(err_protocol!("expected 21 bytes but found {} bytes", buf.len()));
        }
        let data = buf.get_bytes(20);
        buf.advance(1); // NUL-terminator

        Ok(Self { plugin, data })
    }
}

#[derive(Debug)]
pub struct AuthSwitchResponse(pub Vec<u8>);

impl ProtocolEncode<Capabilities> for AuthSwitchResponse {
    fn encode_with(&self, buf: &mut BytesMut, _: Capabilities) -> Result<(), Error> {
        buf.extend_from_slice(&self.0);
        Ok(())
    }
}

#[test]
fn test_decode_auth_switch_packet_data() {
    const AUTH_SWITCH_NO_DATA: &[u8] = b"\xfecaching_sha2_password\x00abcdefghijabcdefghij\x00";

    let p = AuthSwitchRequest::decode_with(AUTH_SWITCH_NO_DATA.into(), true).unwrap();

    assert!(matches!(p.plugin, AuthPlugin::CachingSha2Password));
    assert_eq!(p.data, &b"abcdefghijabcdefghij"[..]);
}

#[test]
fn test_decode_auth_switch_cleartext_disabled() {
    const AUTH_SWITCH_CLEARTEXT: &[u8] = b"\xfemysql_clear_password\x00abcdefghijabcdefghij\x00";

    let e = AuthSwitchRequest::decode_with(AUTH_SWITCH_CLEARTEXT.into(), false).unwrap_err();

    let e_str = e.to_string();

    let expected = "encountered unexpected or invalid data: mysql_cleartext_plugin disabled";

    assert!(
        // Don't want to assert the full string since it contains the module path now.
        e_str.starts_with(expected),
        "expected error string to start with {expected:?}, got {e_str:?}"
    );
}

#[test]
fn test_decode_auth_switch_packet_no_data() {
    const AUTH_SWITCH_NO_DATA: &[u8] = b"\xfemysql_clear_password\x00";

    let p = AuthSwitchRequest::decode_with(AUTH_SWITCH_NO_DATA.into(), true).unwrap();

    assert!(matches!(p.plugin, AuthPlugin::MySqlClearPassword));
    assert_eq!(p.data, Bytes::new());
}

#[test]
fn test_decode_mariadb_auth_switch_nonce() {
    let mut packet = b"\xfeclient_ed25519\x00".to_vec();
    packet.extend_from_slice(&[5; 32]);
    let p = AuthSwitchRequest::decode_with(packet.clone().into(), false).unwrap();
    assert!(matches!(p.plugin, AuthPlugin::Ed25519));
    assert_eq!(p.data, &[5; 32][..]);

    packet.push(0);
    let p = AuthSwitchRequest::decode_with(packet.into(), false).unwrap();
    assert_eq!(p.data.len(), 32);
}
