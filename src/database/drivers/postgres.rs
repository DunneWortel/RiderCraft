use std::sync::Arc;

use anyhow::{Result, anyhow};
use futures::{StreamExt as _, pin_mut};
use rustls::{
    ClientConfig, DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use rustls_platform_verifier::BuilderVerifierExt as _;
use tokio::runtime::{Builder, Runtime};
use tokio_postgres::{Client, Config, SimpleQueryMessage, config::SslMode, types::Type};
use tokio_postgres_rustls::MakeRustlsConnect;

use super::{PATIENCE, Session, Stopper};
use crate::database::{Cell, Outcome, Secure, Source, Table};

struct Postgres {
    client: Client,
    tls: MakeRustlsConnect,
    runtime: Runtime,
}

pub fn connect(source: &Source, password: Option<&str>) -> Result<Box<dyn Session>> {
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let mut config = Config::new();
    config.host(&source.host).port(source.port).user(&source.user).connect_timeout(PATIENCE).application_name("RiderCraft");
    config.password(password.unwrap_or_default());
    if !source.database.is_empty() {
        config.dbname(&source.database);
    }
    config.ssl_mode(match source.secure {
        Secure::Off => SslMode::Disable,
        Secure::IfPossible => SslMode::Prefer,
        Secure::Checked => SslMode::Require,
    });
    let tls = MakeRustlsConnect::new(tls(source.secure == Secure::Checked)?);
    let client = runtime.block_on(async {
        let (client, connection) = config.connect(tls.clone()).await.map_err(plain)?;
        // Goes on whenever this thread waits for an answer.
        tokio::spawn(connection);
        anyhow::Ok(client)
    })?;
    Ok(Box::new(Postgres { client, tls, runtime }))
}

fn tls(checked: bool) -> Result<ClientConfig> {
    let provider = Arc::new(crate::http::ciphers());
    let builder = ClientConfig::builder_with_provider(provider.clone()).with_safe_default_protocol_versions()?;
    Ok(match checked {
        true => builder.with_platform_verifier()?.with_no_client_auth(),
        false => builder.dangerous().with_custom_certificate_verifier(Arc::new(Anyone(provider))).with_no_client_auth(),
    })
}

/// Takes every certificate: what is sent cannot be read, but who reads it is not known.
#[derive(Debug)]
struct Anyone(Arc<CryptoProvider>);

impl ServerCertVerifier for Anyone {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, certificate, signed, &self.0.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, certificate, signed, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// What the server itself says about an error.
fn plain(error: tokio_postgres::Error) -> anyhow::Error {
    let Some(told) = error.as_db_error() else { return error.into() };
    let more = [told.detail(), told.hint()].into_iter().flatten().map(|text| format!("\n{text}"));
    anyhow!("{}{}", told.message(), more.collect::<String>())
}

impl Session for Postgres {
    fn run(&mut self, sql: &str, limit: usize) -> Result<Vec<Outcome>> {
        let client = &self.client;
        self.runtime.block_on(async {
            // Values come as text; what they are is asked first.
            let sorts: Vec<Type> = match client.prepare(sql).await {
                Ok(statement) => statement.columns().iter().map(|column| column.type_().clone()).collect(),
                // Several statements at once cannot be asked about.
                Err(error) if error.to_string().contains("multiple commands") => Vec::new(),
                Err(error) if error.as_db_error().is_some_and(|error| error.message().contains("multiple commands")) => Vec::new(),
                Err(error) => return Err(plain(error)),
            };
            let messages = client.simple_query_raw(sql).await.map_err(plain)?;
            pin_mut!(messages);
            let (mut found, mut table) = (Vec::new(), None::<Table>);
            // Rows beyond the limit are thrown away as they come.
            while let Some(message) = messages.next().await {
                match message.map_err(plain)? {
                    SimpleQueryMessage::RowDescription(columns) => {
                        let columns = columns.iter().map(|column| column.name().to_string()).collect();
                        table = Some(Table { columns, ..Default::default() });
                    }
                    SimpleQueryMessage::Row(row) => {
                        let Some(table) = &mut table else { continue };
                        if table.rows.len() < limit {
                            table.rows.push((0..row.len()).map(|at| cell(row.get(at), sorts.get(at))).collect());
                        } else {
                            table.more = true;
                        }
                    }
                    SimpleQueryMessage::CommandComplete(count) => {
                        found.push(table.take().map_or(Outcome::Changed(count), Outcome::Rows));
                    }
                    _ => {}
                }
            }
            Ok(found)
        })
    }

    fn stopper(&self) -> Stopper {
        let (token, tls) = (self.client.cancel_token(), self.tls.clone());
        Arc::new(move || {
            let Ok(runtime) = Builder::new_current_thread().enable_all().build() else { return };
            _ = runtime.block_on(token.cancel_query(tls.clone()));
        })
    }

    fn closed(&self) -> bool {
        self.client.is_closed()
    }
}

fn cell(text: Option<&str>, sort: Option<&Type>) -> Cell {
    let Some(text) = text else { return Cell::Null };
    let numbers = [Type::INT2, Type::INT4, Type::INT8, Type::FLOAT4, Type::FLOAT8, Type::NUMERIC, Type::OID];
    match sort {
        Some(sort) if *sort == Type::BOOL => Cell::Bool(text == "t"),
        Some(sort) if numbers.contains(sort) => Cell::Number(text.into()),
        Some(sort) if *sort == Type::BYTEA => match text.strip_prefix("\\x") {
            Some(digits) => {
                Cell::Bytes((0..digits.len() / 2).filter_map(|at| u8::from_str_radix(&digits[2 * at..2 * at + 2], 16).ok()).collect())
            }
            None => Cell::Text(text.into()),
        },
        _ => Cell::Text(text.into()),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read as _, Write as _},
        net::{TcpListener, TcpStream},
        thread,
    };

    use crate::database::{Cell, Kind, Outcome, Secure, Source, connect};

    fn message(kind: u8, body: &[u8]) -> Vec<u8> {
        [&[kind], &(body.len() as u32 + 4).to_be_bytes()[..], body].concat()
    }

    /// The type and the rest of what the client says.
    fn read(stream: &mut TcpStream) -> Option<(u8, Vec<u8>)> {
        let mut head = [0; 5];
        stream.read_exact(&mut head).ok()?;
        let length = u32::from_be_bytes(head[1..].try_into().unwrap()) as usize - 4;
        let mut body = vec![0; length];
        stream.read_exact(&mut body).ok()?;
        Some((head[0], body))
    }

    /// A server that wants a password and gives every query one row.
    fn serve(listener: TcpListener) -> Vec<String> {
        let (mut stream, _) = listener.accept().unwrap();
        let mut length = [0; 4];
        stream.read_exact(&mut length).unwrap();
        let mut start = vec![0; u32::from_be_bytes(length) as usize - 4];
        stream.read_exact(&mut start).unwrap();
        stream.write_all(&message(b'R', &3u32.to_be_bytes())).unwrap();
        let (_, password) = read(&mut stream).unwrap();
        let mut said = vec![String::from_utf8_lossy(&password).trim_end_matches('\0').to_string()];
        let ready = message(b'Z', b"I");
        stream.write_all(&[message(b'R', &0u32.to_be_bytes()), ready.clone()].concat()).unwrap();
        // Two columns: a number and a truth.
        let column = |name: &str, sort: u32| {
            [name.as_bytes(), &[0; 7], &sort.to_be_bytes(), &4u16.to_be_bytes(), &[255; 4], &[0; 2]].concat()
        };
        let columns = message(b'T', &[&2u16.to_be_bytes()[..], &column("id", 23), &column("on", 16)].concat());
        while let Some((kind, body)) = read(&mut stream) {
            let answer = match kind {
                b'P' if body.windows(4).any(|part| part == b"oops") => {
                    let error = message(b'E', b"SERROR\0C42601\0Mthat is no SQL\0Htry again\0\0");
                    stream.write_all(&error).unwrap();
                    // Everything up to the end of the question is left out.
                    while read(&mut stream).is_some_and(|(kind, _)| kind != b'S') {}
                    ready.clone()
                }
                b'P' => message(b'1', &[]),
                b'D' => [message(b't', &0u16.to_be_bytes()), columns.clone()].concat(),
                b'S' => ready.clone(),
                b'C' => message(b'3', &[]),
                b'Q' => {
                    said.push(String::from_utf8_lossy(&body).trim_end_matches('\0').to_string());
                    let row = message(b'D', &[&2u16.to_be_bytes()[..], &2u32.to_be_bytes(), b"42", &1u32.to_be_bytes(), b"t"].concat());
                    [columns.clone(), row.clone(), row, message(b'C', b"SELECT 2\0"), ready.clone()].concat()
                }
                _ => break,
            };
            stream.write_all(&answer).unwrap();
        }
        said
    }

    #[test]
    fn a_server_is_asked_in_its_own_words() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || serve(listener));
        let source = Source { host: "127.0.0.1".into(), port, user: "ann".into(), secure: Secure::Off, ..Source::new(Kind::Postgres) };
        let mut session = connect(&source, Some("secret")).unwrap();
        let outcomes = session.run("select 1", 1).unwrap();
        let [Outcome::Rows(table)] = &outcomes[..] else { panic!("{outcomes:?}") };
        assert_eq!(table.columns, ["id", "on"]);
        assert_eq!(table.rows, [[Cell::Number("42".into()), Cell::Bool(true)]]);
        assert!(table.more);
        assert_eq!(session.run("oops", 1).unwrap_err().to_string(), "that is no SQL\ntry again");
        assert_eq!(session.run("select 2", 9).unwrap().len(), 1);
        drop(session);
        assert_eq!(server.join().unwrap(), ["secret", "select 1", "select 2"]);
    }
}
