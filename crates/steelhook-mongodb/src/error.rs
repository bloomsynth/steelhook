use mongodb::error::{Error as DriverError, ErrorKind, WriteFailure};
use steelhook::Error;

const DUPLICATE_KEY: [i32; 3] = [11000, 11001, 12582];

/// Maps a driver error: a duplicate key is `409 Conflict`; anything else is a
/// `500` whose details go to logs only.
pub fn mongo_error(error: DriverError) -> Error {
    if is_duplicate_key(&error) {
        return Error::conflict("A record with this value already exists").with_source(error);
    }
    Error::internal(error)
}

fn is_duplicate_key(error: &DriverError) -> bool {
    match error.kind.as_ref() {
        ErrorKind::Write(WriteFailure::WriteError(e)) => DUPLICATE_KEY.contains(&e.code),
        ErrorKind::Command(e) => DUPLICATE_KEY.contains(&e.code),
        ErrorKind::InsertMany(e) => {
            e.write_errors.as_ref().is_some_and(|errors| errors.iter().any(|w| DUPLICATE_KEY.contains(&w.code)))
        }
        ErrorKind::BulkWrite(e) => e.write_errors.values().any(|w| DUPLICATE_KEY.contains(&w.code)),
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
