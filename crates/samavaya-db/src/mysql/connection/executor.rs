// Ported from SQLx: sqlx-mysql/src/connection/executor.rs

use super::MySqlStream;
use crate::column::{ColumnOrigin, TableColumn};
use crate::executor::{Execute, Executor};
use crate::logger::QueryLogger;
use crate::mysql::HashMap;
use crate::mysql::connection::stream::Waiting;
use crate::mysql::error::Error;
use crate::mysql::io::MySqlBufExt;
use crate::mysql::protocol::response::Status;
use crate::mysql::protocol::statement::{BinaryRow, Execute as StatementExecute, Prepare, PrepareOk, StmtClose};
use crate::mysql::protocol::text::{ColumnDefinition, Query, TextRow};
use crate::mysql::protocol::{Capabilities, Packet};
use crate::mysql::statement::{MySqlStatement, MySqlStatementMetadata};
use crate::mysql::{
    MySql, MySqlArguments, MySqlColumn, MySqlConnection, MySqlQueryResult, MySqlRow, MySqlTypeInfo, MySqlValueFormat,
};
use crate::sql_str::SqlStr;
use crate::stream::try_stream;
use crate::ustr::UStr;
use bytes::Bytes;
use either::Either;
use karmaio::stream::Stream;
use std::sync::Arc;

impl MySqlConnection {
    async fn prepare_statement(&mut self, sql: &str) -> Result<(u32, MySqlStatementMetadata), Error> {
        // https://dev.mysql.com/doc/internals/en/com-stmt-prepare.html
        // https://dev.mysql.com/doc/internals/en/com-stmt-prepare-response.html#packet-COM_STMT_PREPARE_OK

        // Tracked until fully received, so a dropped prepare is drained on next use. Callers
        // have waited until ready, so this is the only reply owed.
        let stream = &mut self.inner.stream;
        stream.waiting.push_back(Waiting::Prepare);
        stream.send_packet(Prepare { query: sql }).await?;

        let ok: PrepareOk = stream.recv().await?;
        *stream.waiting.front_mut().expect("a prepare is waiting") =
            Waiting::prepare_metadata(&ok, stream.capabilities);

        // The metadata is received whole before it is parsed, counting down as it arrives.
        let mut packets = Vec::new();
        while let Some(&Waiting::PrepareMetadata { packets: remaining, .. }) = stream.waiting.front()
            && remaining > 0
        {
            packets.push(stream.recv_packet().await?);
            if let Some(Waiting::PrepareMetadata { packets, .. }) = stream.waiting.front_mut() {
                *packets -= 1;
            }
        }
        stream.waiting.pop_front();
        let mut packets = packets.into_iter();

        // the parameter definitions are very unreliable so we skip over them
        // as we have little use

        if ok.params > 0 {
            for _ in 0..ok.params {
                let _def: ColumnDefinition = next_packet(&mut packets)?.decode_with(stream.capabilities)?;
            }

            if !stream.capabilities.contains(Capabilities::DEPRECATE_EOF) {
                next_packet(&mut packets)?;
            }
        }

        // the column definitions are berefit the type information from the
        // to-be-bound parameters; we will receive the output column definitions
        // once more on execute so we wait for that

        let mut columns = Vec::new();

        let column_names = if ok.columns > 0 {
            parse_result_metadata(&mut packets, stream.capabilities, ok.columns as usize, &mut columns)?
        } else {
            Default::default()
        };

        let id = ok.statement_id;
        let metadata = MySqlStatementMetadata {
            parameters: ok.params as usize,
            columns: Arc::new(columns),
            column_names: Arc::new(column_names),
        };

        Ok((id, metadata))
    }

    async fn get_or_prepare_statement(&mut self, sql: &str) -> Result<(u32, MySqlStatementMetadata), Error> {
        if let Some(statement) = self.inner.cache_statement.get_mut(sql) {
            // <MySqlStatementMetadata> is internally reference-counted
            return Ok((*statement).clone());
        }

        let (id, metadata) = self.prepare_statement(sql).await?;

        // in case of the cache being full, close the least recently used statement
        if let Some((id, _)) = self.inner.cache_statement.insert(sql, (id, metadata.clone())) {
            self.inner.stream.send_packet(StmtClose { statement: id }).await?;
        }

        Ok((id, metadata))
    }

    pub(crate) async fn run(
        &mut self,
        sql: SqlStr,
        arguments: Option<MySqlArguments>,
        persistent: bool,
    ) -> Result<impl Stream<Item = Result<Either<MySqlQueryResult, MySqlRow>, Error>> + '_, Error> {
        let mut logger = QueryLogger::new(sql, self.inner.log_settings.clone());

        self.inner.stream.wait_until_ready().await?;

        // Each command's reply is marked as owed as the command is written, not before: a
        // stream dropped before then must not leave the next use waiting for it.
        Ok(try_stream! {
        let sql = logger.sql().as_str();

            // make a slot for the shared column data
            // as long as a reference to a row is not held past one iteration, this enables us
            // to re-use this memory freely between result sets
            let mut columns = Arc::new(Vec::new());

            let format = if let Some(arguments) = arguments {
                if persistent && self.inner.cache_statement.is_enabled() {
                    let (id, metadata) = self
                        .get_or_prepare_statement(sql)
                        .await?;

                    if arguments.types.len() != metadata.parameters {
                        return Err(
                            err_protocol!(
                                "prepared statement expected {} parameters but {} parameters were provided",
                                metadata.parameters,
                                arguments.types.len()
                            )
                        );
                    }

                    // https://dev.mysql.com/doc/internals/en/com-stmt-execute.html
                    self.inner.stream.waiting.push_back(Waiting::Result);
                    self.inner.stream
                        .send_packet(StatementExecute {
                            statement: id,
                            arguments: &arguments,
                        })
                        .await?;

                    MySqlValueFormat::Binary
                } else {
                    let (id, metadata) = self
                        .prepare_statement(sql)
                        .await?;

                    if arguments.types.len() != metadata.parameters {
                        self.inner.stream.send_packet(StmtClose { statement: id }).await?;
                        return Err(
                            err_protocol!(
                                "prepared statement expected {} parameters but {} parameters were provided",
                                metadata.parameters,
                                arguments.types.len()
                            )
                        );
                    }

                    // https://dev.mysql.com/doc/internals/en/com-stmt-execute.html
                    self.inner.stream.waiting.push_back(Waiting::Result);
                    self.inner.stream
                        .send_packet(StatementExecute {
                            statement: id,
                            arguments: &arguments,
                        })
                        .await?;

                    self.inner.stream.send_packet(StmtClose { statement: id }).await?;

                    MySqlValueFormat::Binary
                }
            } else {
                // https://dev.mysql.com/doc/internals/en/com-query.html
                self.inner.stream.waiting.push_back(Waiting::Result);
                self.inner.stream.send_packet(Query(sql)).await?;

                MySqlValueFormat::Text
            };

            loop {
                // query response is a meta-packet which may be one of:
                //  Ok, Err, ResultSet, or (unhandled) LocalInfileRequest
                let mut packet = self.inner.stream.recv_packet().await?;

                if packet[0] == 0x00 || packet[0] == 0xff {
                    // first packet in a query response is OK or ERR
                    // this indicates either a successful query with no rows at all or a failed query
                    let ok = packet.ok()?;

                    self.inner.status_flags = ok.status;

                    let rows_affected = ok.affected_rows;
                    logger.increase_rows_affected(rows_affected);
                    let done = MySqlQueryResult {
                        rows_affected,
                        last_insert_id: ok.last_insert_id,
                    };

                    r#yield!(Either::Left(done));

                    if ok.status.contains(Status::SERVER_MORE_RESULTS_EXISTS) {
                        // more result sets exist, continue to the next one
                        continue;
                    }

                    self.inner.stream.waiting.pop_front();
                    return Ok(());
                }

                // otherwise, this first packet is the start of the result-set metadata,
                *self.inner.stream.waiting.front_mut().unwrap() = Waiting::Row;

                let num_columns = packet.get_uint_lenenc()?; // column count
                let num_columns = usize::try_from(num_columns)
                    .map_err(|_| err_protocol!("column count overflows usize: {num_columns}"))?;

                // Always reload column names, even for prepared statements (the schema
                // may change between PREPARE and EXECUTE).
                let column_names = Arc::new(recv_result_metadata(&mut self.inner.stream, num_columns, Arc::make_mut(&mut columns)).await?);

                // finally, there will be none or many result-rows
                loop {
                    let packet = self.inner.stream.recv_packet().await?;

                    if packet[0] == 0xfe {
                        let (rows_affected, last_insert_id, status) = if packet.len() < 9 {
                            // EOF packet
                            let eof = packet.eof(self.inner.stream.capabilities)?;
                            (0, 0, eof.status)
                        } else {
                            // OK packet
                            let ok = packet.ok()?;
                            (ok.affected_rows, ok.last_insert_id, ok.status)
                        };

                        self.inner.status_flags = status;
                        r#yield!(Either::Left(MySqlQueryResult {
                            rows_affected,
                            last_insert_id,
                        }));

                        if status.contains(Status::SERVER_MORE_RESULTS_EXISTS) {
                            *self.inner.stream.waiting.front_mut().unwrap() = Waiting::Result;
                            break;
                        }
                        self.inner.stream.waiting.pop_front();
                        return Ok(());
                    }

                    let row = match format {
                        MySqlValueFormat::Binary => packet.decode_with::<BinaryRow, _>(&columns)?.0,
                        MySqlValueFormat::Text => packet.decode_with::<TextRow, _>(&columns)?.0,
                    };

                    let v = Either::Right(MySqlRow {
                        row,
                        format,
                        columns: Arc::clone(&columns),
                        column_names: Arc::clone(&column_names),
                    });

                    logger.increment_rows_returned();

                    r#yield!(v);
                }
            }
        })
    }
}

impl<'c> Executor<'c> for &'c mut MySqlConnection {
    type Database = MySql;

    fn fetch_many<'q, E>(self, mut query: E) -> impl Stream<Item = Result<Either<MySqlQueryResult, MySqlRow>, Error>>
    where
        E: 'q + Execute<'q, Self::Database>,
    {
        let arguments = query.take_arguments().map_err(Error::Encode);
        let persistent = query.persistent();
        let sql = query.sql();

        try_stream! {
            let arguments = arguments?;
            let mut s = self.run(sql, arguments, persistent).await?;

            while let Some(v) = s.next().await.transpose()? {
                r#yield!(v);
            }

            Ok(())
        }
    }

    async fn fetch_optional<'q, E>(self, query: E) -> Result<Option<MySqlRow>, Error>
    where
        E: 'q + Execute<'q, Self::Database>,
    {
        let mut s = self.fetch_many(query);

        // Stops at the first row; the rest is drained on the connection's next use.
        while let Some(v) = s.next().await.transpose()? {
            if let Either::Right(r) = v {
                return Ok(Some(r));
            }
        }

        Ok(None)
    }

    async fn prepare_with(self, sql: SqlStr, _parameters: &[MySqlTypeInfo]) -> Result<MySqlStatement, Error> {
        self.inner.stream.wait_until_ready().await?;

        let metadata = if self.inner.cache_statement.is_enabled() {
            self.get_or_prepare_statement(sql.as_str()).await?.1
        } else {
            let (id, metadata) = self.prepare_statement(sql.as_str()).await?;

            self.inner.stream.send_packet(StmtClose { statement: id }).await?;

            metadata
        };

        Ok(MySqlStatement {
            sql,
            // metadata has internal Arcs for expensive data structures
            metadata: metadata.clone(),
        })
    }
}

fn recv_next_result_column(def: &ColumnDefinition, ordinal: usize) -> Result<MySqlColumn, Error> {
    // if the alias is empty, use the alias
    // only then use the name
    let column_name = def.name()?;

    let name = match (def.name()?, def.alias()?) {
        (_, alias) if !alias.is_empty() => UStr::new(alias),
        (name, _) => UStr::new(name),
    };

    let table = def.table()?;

    let origin = if table.is_empty() {
        ColumnOrigin::Expression
    } else {
        let schema = def.schema()?;

        ColumnOrigin::Table(TableColumn {
            table: if !schema.is_empty() {
                format!("{schema}.{table}").into()
            } else {
                table.into()
            },
            name: column_name.into(),
        })
    };

    let type_info = MySqlTypeInfo::from_column(def);

    Ok(MySqlColumn {
        name,
        type_info,
        ordinal,
        flags: Some(def.flags),
        origin,
    })
}

/// Rejects claimed column counts above the limit MySQL and MariaDB enforce, 4096 per result set,
/// before they size allocations: a hostile server could otherwise force an arbitrarily large one.
fn check_column_count(num_columns: usize) -> Result<(), Error> {
    if num_columns > 4096 {
        return Err(err_protocol!(
            "result-set metadata claims {num_columns} columns but the maximum supported is 4096"
        ));
    }
    Ok(())
}

async fn recv_result_metadata(
    stream: &mut MySqlStream,
    num_columns: usize,
    columns: &mut Vec<MySqlColumn>,
) -> Result<HashMap<UStr, usize>, Error> {
    // the result-set metadata is primarily a listing of each output
    // column in the result-set

    check_column_count(num_columns)?;

    let mut column_names = HashMap::with_capacity(num_columns);

    columns.clear();
    columns.reserve(num_columns);

    for ordinal in 0..num_columns {
        let def: ColumnDefinition = stream.recv().await?;

        let column = recv_next_result_column(&def, ordinal)?;

        column_names.insert(column.name.clone(), ordinal);
        columns.push(column);
    }

    stream.maybe_recv_eof().await?;

    Ok(column_names)
}

/// Like [`recv_result_metadata`], from packets already received. Not in SQLx.
fn parse_result_metadata(
    packets: &mut impl Iterator<Item = Packet<Bytes>>,
    capabilities: Capabilities,
    num_columns: usize,
    columns: &mut Vec<MySqlColumn>,
) -> Result<HashMap<UStr, usize>, Error> {
    check_column_count(num_columns)?;

    let mut column_names = HashMap::with_capacity(num_columns);

    columns.clear();
    columns.reserve(num_columns);

    for ordinal in 0..num_columns {
        let def: ColumnDefinition = next_packet(packets)?.decode_with(capabilities)?;

        let column = recv_next_result_column(&def, ordinal)?;

        column_names.insert(column.name.clone(), ordinal);
        columns.push(column);
    }

    if !capabilities.contains(Capabilities::DEPRECATE_EOF) {
        next_packet(packets)?;
    }

    Ok(column_names)
}

fn next_packet(packets: &mut impl Iterator<Item = Packet<Bytes>>) -> Result<Packet<Bytes>, Error> {
    packets
        .next()
        .ok_or_else(|| err_protocol!("prepared statement metadata ended early"))
}
