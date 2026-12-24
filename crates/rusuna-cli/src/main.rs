use clap::{Parser, Subcommand, ValueEnum};
use rusuna::{Schema, Session, Value};
use rusuna_server::events::EventTrigger;
use serde_json::{Value as Json, json};
use std::fmt;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "rusuna",
    version,
    about = "Compile GraphQL to PostgreSQL",
    propagate_version = true
)]
struct Cli {
    #[arg(long, global = true, value_enum)]
    output: Option<Output>,
    #[arg(long, global = true, overrides_with = "no_debug")]
    debug: bool,
    #[arg(long, global = true, overrides_with = "debug")]
    no_debug: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Copy, ValueEnum)]
enum Output {
    Json,
    Text,
    Table,
}

#[derive(Subcommand)]
enum Command {
    #[command(about = "Inspect schema definitions")]
    Schema {
        #[command(subcommand)]
        command: SchemaCommand,
    },
    #[command(about = "Compile query and mutation documents")]
    Query {
        #[command(subcommand)]
        command: QueryCommand,
    },
    #[command(about = "Generate the SQL of event triggers")]
    Events {
        #[command(subcommand)]
        command: EventsCommand,
    },
}

#[derive(Subcommand)]
enum EventsCommand {
    #[command(
        about = "Print the migration that creates the event tables and the declared triggers"
    )]
    GenerateMigration {
        #[arg(long, default_value = "[]", value_parser = triggers)]
        triggers: Triggers,
    },
}

#[derive(Clone)]
struct Triggers(Vec<EventTrigger>);

#[derive(Subcommand)]
enum SchemaCommand {
    #[command(about = "Generate REST mapping SDL from an OpenAPI document")]
    ImportOpenapi {
        path: PathBuf,
        #[arg(long)]
        source: String,
        #[arg(long)]
        role: Vec<String>,
        #[arg(long)]
        include_tag: Vec<String>,
    },
    #[command(about = "Generate SOAP mapping SDL from a WSDL 1.1 document")]
    ImportWsdl {
        path: PathBuf,
        #[arg(long)]
        source: String,
        #[arg(long)]
        role: Vec<String>,
        #[arg(long)]
        query: Vec<String>,
        #[arg(long)]
        mutation: Vec<String>,
        #[arg(long)]
        port: Option<String>,
        #[arg(
            long,
            help = "Directory that WSDL and XSD imports must stay in [default: the directory of the WSDL file]"
        )]
        import_root: Option<PathBuf>,
    },
    #[command(about = "Validate mapping SDL and list the roles it declares")]
    CheckSdl {
        #[arg(long, value_parser = input)]
        schema: String,
    },
    #[command(about = "Expand mapping SDL into a GraphQL schema")]
    ExpandSdl {
        #[arg(long)]
        role: String,
        #[arg(long, value_parser = input)]
        schema: String,
    },
}

#[derive(Subcommand)]
enum QueryCommand {
    #[command(about = "Compile each selected root field to SQL and parameters")]
    CompileSql {
        #[arg(long)]
        role: String,
        #[arg(long, default_value = "{}", value_parser = session)]
        session: Json,
        #[arg(long, value_parser = input)]
        schema: String,
        #[arg(long, value_parser = input)]
        query: String,
        #[arg(long, value_parser = input)]
        operation_name: Option<String>,
        #[arg(long, default_value = "{}", value_parser = variables)]
        variables: Json,
    },
}

fn input(value: &str) -> Result<String, String> {
    match value.strip_prefix("file://") {
        Some(path) => std::fs::read_to_string(path).map_err(|e| format!("cannot read {path}: {e}")),
        None => Ok(value.to_string()),
    }
}

fn json_object(value: &str, name: &str) -> Result<Json, String> {
    let value: Json =
        serde_json::from_str(&input(value)?).map_err(|e| format!("invalid {name} JSON: {e}"))?;
    if !value.is_object() {
        return Err(format!("{name} must be a JSON object"));
    }
    Ok(value)
}

fn variables(value: &str) -> Result<Json, String> {
    json_object(value, "variables")
}

fn session(value: &str) -> Result<Json, String> {
    json_object(value, "session")
}

fn triggers(value: &str) -> Result<Triggers, String> {
    serde_json::from_str(&input(value)?)
        .map(Triggers)
        .map_err(|e| format!("triggers must be a JSON array of trigger objects: {e}"))
}

#[derive(Debug)]
enum Error {
    Schema(rusuna::Error),
    Events(rusuna_server::events::Error),
    OpenApi(String),
    Wsdl(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Schema(error) => error.fmt(f),
            Error::Events(error) => error.fmt(f),
            Error::OpenApi(error) | Error::Wsdl(error) => f.write_str(error),
        }
    }
}

impl From<rusuna::Error> for Error {
    fn from(error: rusuna::Error) -> Self {
        Error::Schema(error)
    }
}

impl From<rusuna_server::events::Error> for Error {
    fn from(error: rusuna_server::events::Error) -> Self {
        Error::Events(error)
    }
}

fn parameter(value: Value) -> Json {
    match value {
        Value::Int(v) => json!(v),
        Value::Float(v) => json!(v),
        Value::Text(v) => json!(v),
        Value::Bool(v) => json!(v),
        Value::Null => Json::Null,
    }
}

fn execute(command: Command) -> Result<Json, Error> {
    match command {
        Command::Schema {
            command:
                SchemaCommand::ImportOpenapi {
                    path,
                    source,
                    role,
                    include_tag,
                },
        } => rusuna_cli::import_openapi(&path, &source, &role, &include_tag)
            .map(|sdl| json!({"Sdl": sdl}))
            .map_err(Error::OpenApi),
        Command::Schema {
            command:
                SchemaCommand::ImportWsdl {
                    path,
                    source,
                    role,
                    query,
                    mutation,
                    port,
                    import_root,
                },
        } => rusuna_cli::import_wsdl(
            &path,
            &source,
            &role,
            &query,
            &mutation,
            port.as_deref(),
            import_root.as_deref(),
        )
        .map(|sdl| json!({"Sdl": sdl}))
        .map_err(Error::Wsdl),
        Command::Schema {
            command: SchemaCommand::CheckSdl { schema },
        } => Ok(json!({"Roles": Schema::from_sdl(&schema)?.roles()})),
        Command::Schema {
            command: SchemaCommand::ExpandSdl { schema, role },
        } => Ok(json!({"Sdl": Schema::from_sdl(&schema)?.expanded_sdl(&role)?})),
        Command::Query {
            command:
                QueryCommand::CompileSql {
                    role,
                    session,
                    schema,
                    query,
                    operation_name,
                    variables,
                },
        } => {
            let fields = Schema::from_sdl(&schema)?.compile(
                &query,
                &variables,
                operation_name.as_deref(),
                &Session::from_json(role, &session)?,
            )?;
            Ok(
                json!({"Fields": fields.into_iter().map(|f| json!({"ResponseKey": f.response_key, "Mutation": f.mutation, "Sql": f.compiled.sql, "Params": f.compiled.params.into_iter().map(parameter).collect::<Vec<_>>()})).collect::<Vec<_>>()}),
            )
        }
        Command::Events {
            command: EventsCommand::GenerateMigration { triggers },
        } => Ok(json!({"Sql": rusuna_server::events::migration(&triggers.0)?})),
    }
}

fn output(value: &Json, format: Output) -> String {
    match format {
        Output::Json => serde_json::to_string_pretty(value).unwrap(),
        Output::Text | Output::Table => {
            if let Some(text) = value.get("Sdl").or_else(|| value.get("Sql")) {
                return text.as_str().unwrap().trim_end().into();
            }
            if let Some(roles) = value.get("Roles").and_then(Json::as_array) {
                let rows = roles.iter().map(|role| role.as_str().unwrap());
                return if matches!(format, Output::Table) {
                    std::iter::once("Role")
                        .chain(rows)
                        .collect::<Vec<_>>()
                        .join("\n")
                } else {
                    rows.collect::<Vec<_>>().join("\n")
                };
            }
            let rows = value["Fields"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| {
                    format!(
                        "{}\t{}\t{}",
                        f["ResponseKey"].as_str().unwrap(),
                        f["Sql"].as_str().unwrap(),
                        f["Params"]
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            if matches!(format, Output::Table) {
                format!("ResponseKey\tSql\tParams\n{rows}")
            } else {
                rows
            }
        }
    }
}

fn main() -> ExitCode {
    let mut args: Vec<_> = std::env::args_os().collect();
    if args.len() >= 2
        && args.last().is_some_and(|v| v == "help")
        && args[1..args.len() - 1].iter().all(|v| {
            [
                "schema",
                "query",
                "events",
                "check-sdl",
                "expand-sdl",
                "import-openapi",
                "import-wsdl",
                "compile-sql",
                "generate-migration",
            ]
            .iter()
            .any(|name| v == name)
        })
    {
        *args.last_mut().unwrap() = "--help".into();
    }
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(error) => {
            let code = if error.use_stderr() { 252 } else { 0 };
            if error.print().is_err() {
                return ExitCode::from(255);
            }
            return ExitCode::from(code);
        }
    };
    let format = cli.output.unwrap_or(
        if matches!(
            &cli.command,
            Command::Schema {
                command: SchemaCommand::ImportOpenapi { .. } | SchemaCommand::ImportWsdl { .. }
            }
        ) {
            Output::Text
        } else {
            Output::Json
        },
    );
    match execute(cli.command) {
        Ok(value) => {
            if writeln!(io::stdout().lock(), "{}", output(&value, format)).is_err() {
                return ExitCode::from(255);
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            let message = if cli.debug {
                format!("{error:?}")
            } else {
                error.to_string()
            };
            if writeln!(io::stderr().lock(), "{}", json!({"Error": message})).is_err() {
                return ExitCode::from(255);
            }
            ExitCode::from(if matches!(error, Error::OpenApi(_) | Error::Wsdl(_)) {
                2
            } else {
                254
            })
        }
    }
}
