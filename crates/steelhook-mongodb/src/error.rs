use mongodb::error::{Error as DriverError, ErrorKind, WriteFailure};
use steelhook::Error;

const DUPLICATE_KEY: [i32; 3] = [11000, 11001, 12582];
const WRITE_CONFLICT: [i32; 1] = [112];

/// Maps a driver error:
///
/// - a duplicate key is `409 Conflict` ("A record with this value already
///   exists");
/// - a write conflict (server code 112, usually two transactions writing the
///   same document) is `409 Conflict` ("The record was changed by another
///   operation; try again");
/// - anything else is a `500` whose details go to logs only.
///
/// The driver error is kept as the source, so
/// [`run_transaction`](crate::run_transaction) still sees its labels and
/// retries transient errors.
pub fn mongo_error(error: DriverError) -> Error {
    if has_code(&error, &DUPLICATE_KEY) {
        return Error::conflict("A record with this value already exists").with_source(error);
    }
    if has_code(&error, &WRITE_CONFLICT) {
        return Error::conflict("The record was changed by another operation; try again").with_source(error);
    }
    Error::internal(error)
}

fn has_code(error: &DriverError, codes: &[i32]) -> bool {
    match error.kind.as_ref() {
        ErrorKind::Write(WriteFailure::WriteError(e)) => codes.contains(&e.code),
        ErrorKind::Command(e) => codes.contains(&e.code),
        ErrorKind::InsertMany(e) => {
            e.write_errors.as_ref().is_some_and(|errors| errors.iter().any(|w| codes.contains(&w.code)))
        }
        ErrorKind::BulkWrite(e) => e.write_errors.values().any(|w| codes.contains(&w.code)),
        _ => false,
    }
}

/// `.map_mongo_err()` on driver results.
pub trait MongoErrorExt<T> {
    fn map_mongo_err(self) -> steelhook::Result<T>;
}

impl<T> MongoErrorExt<T> for Result<T, DriverError> {
    fn map_mongo_err(self) -> steelhook::Result<T> {
        self.map_err(mongo_error)
    }
}
