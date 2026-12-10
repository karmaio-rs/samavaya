use crate::Either;
use crate::any::{Any, AnyColumn, AnyTypeInfo};
use crate::sql_str::SqlStr;
use crate::statement::Statement;

/// A prepared statement on the run-time backend.
#[derive(Debug, Clone)]
pub struct AnyStatement {
    pub(crate) sql: SqlStr,
    pub(crate) parameters: Option<Either<Vec<AnyTypeInfo>, usize>>,
    pub(crate) columns: Vec<AnyColumn>,
}

impl AnyStatement {
    pub(crate) fn from_concrete<S>(
        statement: S,
        convert: impl Fn(&<S::Database as crate::Database>::TypeInfo) -> AnyTypeInfo,
    ) -> Self
    where
        S: Statement,
        <S::Database as crate::Database>::Column: Clone,
        AnyColumn: From<<S::Database as crate::Database>::Column>,
    {
        let parameters = statement.parameters().map(|p| match p {
            Either::Left(types) => Either::Left(types.iter().map(&convert).collect()),
            Either::Right(count) => Either::Right(count),
        });
        let columns = statement.columns().iter().cloned().map(AnyColumn::from).collect();
        Self {
            sql: statement.into_sql(),
            parameters,
            columns,
        }
    }
}

impl Statement for AnyStatement {
    type Database = Any;

    fn into_sql(self) -> SqlStr {
        self.sql
    }

    fn sql(&self) -> &SqlStr {
        &self.sql
    }

    fn parameters(&self) -> Option<Either<&[AnyTypeInfo], usize>> {
        self.parameters.as_ref().map(|p| match p {
            Either::Left(types) => Either::Left(types.as_slice()),
            Either::Right(count) => Either::Right(*count),
        })
    }

    fn columns(&self) -> &[AnyColumn] {
        &self.columns
    }
}
