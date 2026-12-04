<p align="center">
  <a href="https://fiscalbase.io/api-facturacion-electronica-sri-ecuador?utm_source=sdk-rust&amp;utm_medium=readme"><img src="https://assets.fiscalbase.io/packages/sdk-rust/banner.svg" alt="Fiscalbase para Rust: del pedido a la factura autorizada" width="100%"></a>
</p>

# Fiscalbase para Rust

Consulta un contribuyente por RUC o cédula desde tu servidor. Con el mismo cliente asíncrono puedes emitir los seis comprobantes electrónicos de Ecuador, seguir su autorización en el SRI y recuperar el XML y el PDF.

[Consultar un RUC](#consulta-un-contribuyente) · [Emitir una factura](#emite-una-factura-en-sandbox) · [Referencia pública](https://docs.fiscalbase.io/reference) · [In English](#in-english)

## Instalación

El crate `fiscalbase` aún no está publicado en crates.io. Desde tu aplicación, añade el SDK directamente desde el repositorio público y activa Tokio para los ejemplos:

```sh
cargo add --git https://github.com/fiscalbase/sdk-rust.git fiscalbase
cargo add tokio --features macros,rt-multi-thread
```

Si necesitas fijar una revisión, añade `--rev <commit>` al primer comando. Guarda la clave en la variable de entorno `FISCALBASE_API_KEY` del servidor. Usa una clave de [Sandbox](https://sandbox.fiscalbase.io/sign-up) para probar sin emitir comprobantes con validez tributaria.

## Consulta un contribuyente

El RUC `1790012345001` es ficticio y sirve para probar en Sandbox. La consulta no crea un contacto ni emite una factura:

```rust,no_run
use fiscalbase::Fiscalbase;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let key = std::env::var("FISCALBASE_API_KEY")?;
    if !key.starts_with("fb_sandbox_") {
        return Err("Usa una clave de Sandbox".into());
    }
    let api = Fiscalbase::new(key)?;
    let cliente = api.taxpayers().lookup("1790012345001").await?.data;
    println!("{}", cliente.name);
    if let Some(registro) = cliente.registration {
        println!("{}", registro.status);
    }
    Ok(())
}
```

Con un RUC, `name` es la razón social. Con una cédula, es el nombre del titular; si no tiene RUC, `registration` puede ser `None`. Una identificación que el SRI no conoce devuelve `404`. Si `stale` es `true`, el registro no respondió y recibiste datos de una consulta anterior.

## Emite una factura en Sandbox

Primero calcula los importes sin emitir. Al confirmar el pedido, envía la misma venta con el `preview_id` y una clave de idempotencia que ya hayas guardado con el pedido. Los importes se escriben como cadenas decimales.

```rust,no_run
use fiscalbase::{Fiscalbase, models::{
    CreateInvoice, InvoiceLine, InvoicePayment, IssueOptions, Iva, IvaRate,
    LineTax, PaymentMethod, SaleBuyer,
}};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let key = std::env::var("FISCALBASE_API_KEY")?;
    if !key.starts_with("fb_sandbox_") {
        return Err("Usa una clave de Sandbox".into());
    }
    let api = Fiscalbase::new(key)?;
    let iva = LineTax::Iva(Box::new(Iva::new(IvaRate::Iva15)));
    let linea = InvoiceLine::new("Café", "1", "1.00", vec![iva]);
    let pago = InvoicePayment::new(PaymentMethod::SinSistemaFinanciero);
    let venta = CreateInvoice::new(SaleBuyer::ConsumidorFinal(Box::default()), vec![linea], vec![pago]);
    let previa = api.invoices().preview(&venta, &Default::default()).await?.data;
    println!("Total: {}", previa.total.as_deref().ok_or("La previa no tiene total")?);

    let opciones = IssueOptions { preview_id: Some(previa.preview_id), ..Default::default() };
    let factura = api.invoices().create(&venta, "pedido-1041", &opciones).await?.data;
    println!("{}: {}", factura.id, factura.status);
    Ok(())
}
```

Un `201` confirma la emisión; la autorización aún puede estar pendiente. Si pierdes la respuesta, conserva el cuerpo, las opciones originales y la clave. Repite **esa misma petición** para recuperar el resultado sin numerar otra factura. Cada pedido distinto necesita su propia clave.

### Autorización, archivos y devoluciones

Espera el evento firmado `invoice.authorized` antes de entregar el comprobante. Con su ID:

| Acción | Método |
| --- | --- |
| Verificar negocio y ambiente de la clave | `api.account().me()` |
| Consultar el comprobante | `api.documents().get(id)` |
| Obtener XML autorizado como `String` o PDF como `Vec<u8>` | `api.documents().xml(id)` / `api.documents().pdf(id)` |
| Consultar las cantidades que aún puedes devolver | `api.invoices().returnable(id)` |
| Corregir y reenviar una factura devuelta | `api.invoices().resubmit(id, &correccion, clave)` |

Si el archivo responde `409 file_not_ready`, vuelve a pedir **el archivo** con el mismo ID. Para devolver parte de una venta, consulta `returnable` y prepara la nota con `modified_document.document_id`, `reason` y las cantidades que acreditas por línea. Una nota de crédito no devuelve dinero por sí sola.

`invoices()`, `credit_notes()`, `debit_notes()`, `withholdings()`, `delivery_notes()` y `purchase_settlements()` ofrecen `preview`, `create` y `resubmit`, cada uno con el tipo de entrada y de respuesta del comprobante.

### Convierte una proforma en factura

`api.quotes()` reúne `create`, `list`, `get`, `update`, `delete`, `send`, `accept`, `duplicate`, `pdf` y `convert`. La proforma se puede enviar y aceptar sin emitir un comprobante. **`convert` sí emite una factura**:

```rust
use fiscalbase::{Fiscalbase, Result, models::Invoice};

async fn facturar_proforma(api: &Fiscalbase, id: &str, clave: &str) -> Result<Invoice> {
    let respuesta = api.quotes().convert(id, &Default::default(), clave, &Default::default()).await?;
    Ok(respuesta.data)
}
```

Usa la misma clave de conversión si pierdes la respuesta. Más tarde `quotes().get(id)` devuelve la referencia a la factura en `invoice`.

## Lee documentos por páginas

`documents().list(&filtros)` devuelve una página con sus cursores. `iterate(filtros)` pide otra página solo cuando la necesitas. Para consumir el stream añade `futures-util` a tu aplicación:

```rust
use fiscalbase::{Fiscalbase, Result, models::DocumentFilters};
use futures_util::TryStreamExt;

async fn leer_primero(api: &Fiscalbase) -> Result<()> {
    let filtros = DocumentFilters { limit: Some(25), ..Default::default() };
    let mut documentos = std::pin::pin!(api.documents().iterate(filtros));
    if let Some(documento) = documentos.try_next().await? {
        println!("{documento:?}");
    }
    Ok(())
}
```

## Verifica webhooks sin una API key

Pasa los **bytes originales** del cuerpo y las cabeceras de la entrega. El secreto `whsec_…` pertenece al endpoint, no a la clave del cliente.

```rust
use fiscalbase::{HeaderMap, webhooks::{verify_webhook, KnownEvent}};

fn recibir(body: &[u8], headers: &HeaderMap, secreto: &str) -> Result<(), Box<dyn std::error::Error>> {
    let entrega = verify_webhook(body, headers, secreto)?;
    if let Some(KnownEvent::InvoiceAuthorized(factura)) = entrega.typed_event()? {
        println!("Factura autorizada: {}", factura.id);
    }
    Ok(())
}
```

`verify_webhook` verifica la firma Standard Webhooks, la antigüedad de la entrega (cinco minutos en ambos sentidos), la forma del sobre y la coincidencia entre `id` y `webhook-id`. `typed_event()` interpreta el recurso por separado. Si llega una versión o un tipo nuevo, devuelve `Ok(None)`; los datos originales siguen en `entrega.data`. Deduplica por `entrega.id` y responde `2xx` cuando el evento esté guardado.

## Errores, reintentos y cancelación

Cada operación devuelve `Result<Response<T>>`. En `Ok`, `data`, `status`, `headers` y `request_id` corresponden a la misma respuesta. En `Error::Api`, `status` es el estado HTTP real; `problem` contiene el problema tipado (incluidos `type`, `code` y los errores por campo) cuando la API lo envía. El cuerpo sigue disponible si un intermediario devuelve HTML. Guarda `error.request_id()` para soporte.

El plazo predeterminado es de 30 segundos e incluye hasta dos reintentos. El cliente reintenta lecturas y peticiones `POST` JSON con clave de idempotencia ante errores de transporte, `429`, `500`, `502`, `503`, `504` o `409 idempotency_key_in_progress`. Respeta `Retry-After`; si la espera excede el plazo, devuelve el error HTTP. No reintenta `idempotency_key_reused`. Para ajustar el plazo y el número de reintentos:

```rust
use fiscalbase::Fiscalbase;
use std::time::Duration;

let api = Fiscalbase::builder("fb_sandbox_ejemplo")
    .timeout(Duration::from_secs(10))
    .max_retries(0)
    .build()?;
Ok::<(), fiscalbase::Error>(())
```

Descartar el futuro cancela la espera y los reintentos pendientes. Puedes hacerlo con `tokio::select!` o `tokio::time::timeout`. **Cancelar la espera no anula una emisión que ya llegó al servidor.** En `stream_events`, el plazo cubre la apertura; quien consume el stream controla cuánto tiempo espera después.

## Contrato público

`fiscalbase::models` contiene los tipos generados. Además de los recursos anteriores, `Fiscalbase` expone cada `operationId` de la [API pública](https://api.fiscalbase.io/openapi.json) como método en `snake_case`: por ejemplo, `ec_get_contact` y `ec_list_products`. Las respuestas aceptan nuevos valores de enumeraciones y campos adicionales. Los tipos de petición describen la estructura; el servidor comprueba los formatos, los límites y las reglas tributarias.

| Prefijo de la clave | Ambiente | Servidor |
| --- | --- | --- |
| `fb_sandbox_` | Simulador | `api-sandbox.fiscalbase.io` |
| `fb_live_` | Producción | `api.fiscalbase.io` |
| `fb_test_` | Pruebas del SRI con habilitación previa | `api.fiscalbase.io` |

## Contribuir

Usa Rust estable y Cargo. `cargo test --locked` prueba el cliente contra un servidor HTTP local y compila los ejemplos, sin credenciales. Para actualizar el contrato, revisa `spec/openapi.json`, ejecuta `python3 scripts/generate.py` y confirma los tipos y operaciones regenerados. Instalar la crate no requiere Python ni generar código.

[Licencia Apache 2.0](./LICENSE).

## In English

Use this async Rust client to look up an Ecuadorian taxpayer by RUC or cédula. Try the fictional Sandbox RUC `1790012345001`. To invoice an order, preview it, issue it with a stable idempotency key, and wait for a verified `invoice.authorized` event before delivering the XML or PDF. The `fiscalbase` crate is not yet on crates.io; install it from GitHub with `cargo add --git https://github.com/fiscalbase/sdk-rust.git fiscalbase`.
