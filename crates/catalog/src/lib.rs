//! The databases: the Discogs catalog (its schema, its build from the dumps and the swap to
//! a rebuilt one), the community database the sync fills, the downloads store, the
//! owner's feedback, Rediscover's not-now marks, the history of plays, and the scores
//! computed from the catalog with the seed lists and the lately list kept; and the backup's
//! copy of the databases that can't be rebuilt.

pub mod backup;
pub mod build;
pub mod community;
pub mod discogs;
pub mod download;
pub mod error;
pub mod feedback;
pub mod history;
pub mod not_now;
pub mod score;
pub mod seed_list;
mod sqlite;
pub mod swap;
