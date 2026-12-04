use crate::{
    Error, Result,
    models::{DocumentFilters, DocumentListDataItem},
    resources::Documents,
};
use futures_core::Stream;
use std::collections::HashSet;

impl<'a> Documents<'a> {
    /// Read one page at a time as the stream is polled. Dropping it cancels pending I/O.
    pub fn iterate(
        &self,
        mut options: DocumentFilters,
    ) -> impl Stream<Item = Result<DocumentListDataItem>> + Send + 'a + use<'a> {
        let api = self.0;
        async_stream::try_stream! {
            let mut visited = HashSet::new();
            loop {
                if let Some(cursor) = &options.cursor
                    && !visited.insert(cursor.clone()) {
                    Err(Error::RepeatedCursor)?;
                }
                let page = api.documents().list(&options).await?.data;
                for item in page.data {
                    yield item;
                }
                options.cursor = page.next_cursor;
                if options.cursor.is_none() {
                    break;
                }
            }
        }
    }
}
