use rusuna_server::graphql::{Builder, SoapSource, SoapVersion};
use std::collections::HashMap;
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let address = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:3000".into());
    let version = match std::env::args().nth(2).as_deref() {
        None | Some("1.1") => SoapVersion::V1_1,
        Some("1.2") => SoapVersion::V1_2,
        Some(_) => return Err("expected SOAP version 1.1 or 1.2".into()),
    };
    let source = SoapSource::new(
        "countryinfo",
        "http://webservices.oorsprong.org/websamples.countryinfo/CountryInfoService.wso",
    )?
    .version(version)
    .header("user-agent", "soap-probe/1.0")?;
    let schema = Arc::new(rusuna::Schema::from_sdl(include_str!(
        "countryinfo.graphql"
    ))?);
    let anonymous = Builder::new(schema, "anonymous")
        .soap(source)
        .build()?
        .schema()
        .finish()?;
    let app = axum::Router::new().route(
        "/graphql",
        rusuna_server::routes::graphql(
            HashMap::from([("anonymous".into(), anonymous)]),
            |_| async { Ok(rusuna::Session::new("anonymous")) },
        ),
    );
    let listener = tokio::net::TcpListener::bind(address).await?;
    println!(
        "GraphQL endpoint at http://{}/graphql",
        listener.local_addr()?
    );
    axum::serve(listener, app).await?;
    Ok(())
}
