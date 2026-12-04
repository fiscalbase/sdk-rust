use crate::{
    Fiscalbase, Response, Result,
    client::key_header,
    models::{CreateImport, IdempotencyOptions, Import},
};
use reqwest::multipart::{Form, Part};

impl Fiscalbase {
    /// Upload the multipart alternative to `ec_create_import`. File uploads are never replayed.
    pub async fn ec_create_import_files(
        &self,
        upload: CreateImport,
        options: &IdempotencyOptions,
    ) -> Result<Response<Import>> {
        let mut form = Form::new();
        for file in upload.file {
            form = form.part("file", Part::bytes(file.bytes).file_name(file.file_name));
        }
        let mut request = self
            .http
            .post(self.url(&["v1", "ec", "imports"])?)
            .multipart(form);
        if let Some(key) = &options.idempotency_key {
            request = request.header("idempotency-key", key_header(key)?);
        }
        self.json(request).await
    }
}
