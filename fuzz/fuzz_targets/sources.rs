#![no_main]
//! What comes back from Garmin, intervals.icu, and Ride with GPS: the JSON payloads,
//! the zip archive, and the file inside it.

use std::cell::RefCell;
use std::time::Duration;

use induction::db::Config;
use induction_fuzz::{Bytes, Store, timed};
use libfuzzer_sys::fuzz_target;

thread_local! {
    static STORE: RefCell<Store> = RefCell::new(Store::new());
}

fuzz_target!(|data: &[u8]| {
    induction_fuzz::allow_caught_panics();
    let mut b = Bytes(data);
    let pick = b.u8();

    STORE.with_borrow_mut(|store| {
        store.tick();
        let config = Config::default();
        timed("sources", data, Duration::from_millis(250), || match pick % 3 {
            0 => {
                let n = b.u16() as usize;
                let list = b.take(n);
                let _ = induction::external::garmin::fuzzing::ingest(&store.db, &config, list, b.0);
                store.check(&config);
            }
            1 => {
                let n = b.u16() as usize;
                let list = b.take(n);
                let n = b.u16() as usize;
                let meta = b.take(n);
                let _ = induction::external::intervals_icu::fuzzing::ingest(
                    &store.db, &config, list, meta, b.0,
                );
                store.check(&config);
            }
            _ => {
                let n = b.u16() as usize;
                let list = b.take(n);
                let n = b.u16() as usize;
                let trip = b.take(n);
                let _ = induction::external::ridewithgps::fuzzing::ingest(
                    &store.db, &config, list, trip, b.0,
                );
                store.check(&config);
            }
        });
    });
});
