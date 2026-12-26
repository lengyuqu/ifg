//! Orchestration for `ifg api`: validation, placeholder context, fields,
//! headers, caching, pagination and output rendering.

use ifg_client::{
    is_reserved_request_header, paginate_api, placeholder_needs, resolve_api_path, ApiPagination,
    ApiPaginationError, ApiRequest, ApiResponse, HeaderName, HeaderValue, Method, PathPlaceholders,
    Version,
};
use serde_json::Value;

use super::api_cache::{self, CacheStore};
use super::api_fields;
use super::bootstrap;
use crate::cli::{ApiArgs, Cli};
use crate::error::AppError;
use crate::output;

pub async fn run(args: &ApiArgs, cli: &Cli) -> Result<(), AppError> {
    let method = parse_method(&args.method)?;
    let headers = parse_headers(&args.headers)?;
    validate_combinations(args, cli, &method)?;
    let cache_ttl = match &args.cache {
        Some(raw) => Some(api_cache::parse_ttl(raw)?),
        None => None,
    };
    let cache_ttl = if args.no_cache { None } else { cache_ttl };

    let raw_fields = api_fields::parse_raw_fields(&args.fields)?;
    let typed_defs = api_fields::parse_typed_defs(&args.typed_fields)?;
    api_fields::validate_typed_for_method(&typed_defs, &method)?;
    let stdin_reads = usize::from(args.input.as_deref() == Some("-"))
        + api_fields::count_stdin_typed(&args.typed_fields);
    if stdin_reads > 1 {
        return Err(AppError::Usage(
            "stdin can be read only once: use either --input - or one -F KEY=@-".into(),
        ));
    }
    api_fields::validate_structure(&raw_fields, &typed_defs, &method)?;

    let ctx = bootstrap(cli)?;
    let resolved_path = resolve_path(&args.path, cli.repo.as_deref(), &ctx.host)?;
    let built = api_fields::build_fields(&raw_fields, &typed_defs, &method)?;
    let mut path = resolved_path;
    if !built.query.is_empty() {
        append_query(&mut path, &built.query);
    }
    let body = if method == Method::GET {
        None
    } else if let Some(file) = &args.input {
        Some(read_json_body(file)?)
    } else {
        built.body
    };

    let scoped = match args.org_grant.as_deref() {
        Some(selector) => Some(super::auth::grants::scoped_client(&ctx.client, selector).await?),
        None => None,
    };
    let client = scoped.as_ref().unwrap_or(&ctx.client);

    if args.paginate {
        let request = ApiRequest {
            method: Method::GET,
            path,
            body: None,
            headers,
        };
        let pagination = paginate_api(client, &request)
            .await
            .map_err(map_pagination_error)?;
        return render_paginated(args, cli, pagination);
    }

    // Cache only anonymous GETs with no/allowlisted representation headers.
    let cache_candidate = cache_ttl.is_some()
        && method == Method::GET
        && ctx.host.token.is_none()
        && !api_cache::has_credential_query(&path)
        && headers
            .iter()
            .all(|(name, _)| api_cache::is_cache_key_header(name));
    let cache_store = if cache_candidate {
        let dir = crate::config::config_dir().ok_or_else(|| {
            AppError::Usage(
                "--cache needs a config directory (set IRONFORGE_CONFIG_DIR, XDG_CONFIG_HOME or HOME)"
                    .into(),
            )
        })?;
        Some(CacheStore::open(&dir)?)
    } else {
        None
    };
    let cache_key = match (&cache_store, cache_candidate) {
        (Some(store), true) => Some(store.key(ctx.client.base_url(), &path, &headers)),
        _ => None,
    };

    if let (Some(store), Some(key)) = (&cache_store, &cache_key) {
        if let Some(cached) = store.lookup(key) {
            return render_cached(args, cli, &cached);
        }
    }

    let request = ApiRequest {
        method,
        path,
        body,
        headers,
    };
    let response = client.send_api(&request).await.map_err(AppError::Client)?;

    if let (Some(store), Some(key), Some(requested)) = (&cache_store, &cache_key, cache_ttl) {
        if let Some(effective) = api_cache::cacheable_response_ttl(
            response.status.as_u16(),
            &response.headers,
            requested,
        ) {
            store.store(key, &response.body, effective);
        }
    }
    render_response(args, cli, &response)
}

fn validate_combinations(args: &ApiArgs, cli: &Cli, method: &Method) -> Result<(), AppError> {
    if args.org_grant.is_some()
        && (args.cache.is_some()
            || args.headers.iter().any(|raw| {
                raw.split_once(':')
                    .is_some_and(|(name, _)| name.trim().eq_ignore_ascii_case("cookie"))
            }))
    {
        return Err(AppError::Usage(
            "--org-grant cannot be combined with --cache or a Cookie header".into(),
        ));
    }
    if args.jq_raw && cli.jq.is_none() {
        return Err(AppError::Usage("--jq-raw requires --jq".into()));
    }
    if cli.jq.is_some() && cli.template.is_some() {
        return Err(AppError::Usage(
            "--jq and --template are mutually exclusive".into(),
        ));
    }
    if args.slurp && !args.paginate {
        return Err(AppError::Usage("--slurp requires --paginate".into()));
    }
    if args.paginate && method != Method::GET {
        return Err(AppError::Usage("--paginate requires GET".into()));
    }
    if cli.jq.is_some() && method != Method::GET {
        return Err(AppError::Usage("--jq requires GET".into()));
    }
    if args.slurp && (cli.jq.is_some() || cli.template.is_some()) {
        return Err(AppError::Usage(
            "--slurp cannot be combined with --jq or --template".into(),
        ));
    }
    if args.silent && (cli.jq.is_some() || cli.template.is_some()) {
        return Err(AppError::Usage(
            "--silent cannot be combined with --jq or --template".into(),
        ));
    }
    let cache_active = args.cache.is_some() && !args.no_cache;
    if args.include && (cli.structured() || args.paginate || args.slurp || cache_active) {
        return Err(AppError::Usage(
            "--include cannot be combined with --json, --template, --jq, --paginate, --slurp or --cache"
                .into(),
        ));
    }
    if cache_active && (args.paginate || args.slurp) {
        return Err(AppError::Usage(
            "--cache cannot be combined with --paginate or --slurp".into(),
        ));
    }
    if args.input.is_some() && method == Method::GET {
        return Err(AppError::Usage("--input requires a non-GET -X".into()));
    }
    if args.input.is_some() && (!args.fields.is_empty() || !args.typed_fields.is_empty()) {
        return Err(AppError::Usage(
            "--input and --field/--typed-field are mutually exclusive".into(),
        ));
    }
    Ok(())
}

fn parse_method(method: &str) -> Result<Method, AppError> {
    match method.to_ascii_uppercase().as_str() {
        "GET" => Ok(Method::GET),
        "HEAD" => Ok(Method::HEAD),
        "POST" => Ok(Method::POST),
        "PUT" => Ok(Method::PUT),
        "PATCH" => Ok(Method::PATCH),
        "DELETE" => Ok(Method::DELETE),
        other => Err(AppError::Usage(format!("unknown method '{other}'"))),
    }
}

fn parse_headers(headers: &[String]) -> Result<Vec<(HeaderName, HeaderValue)>, AppError> {
    let mut out = Vec::with_capacity(headers.len());
    let mut content_types = 0usize;
    for raw in headers {
        let (name, value) = raw
            .split_once(':')
            .ok_or_else(|| AppError::Usage("invalid header: expected NAME: VALUE".into()))?;
        let name = name.trim();
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
        {
            return Err(AppError::Usage(
                "invalid header name: use an HTTP token such as X-Name".into(),
            ));
        }
        if is_reserved_request_header(name) {
            return Err(AppError::Usage(format!(
                "header '{name}' is managed by ifg and cannot be overridden"
            )));
        }
        let value = value.trim_matches([' ', '\t']);
        if value.chars().any(|ch| ch.is_control()) {
            return Err(AppError::Usage(format!(
                "invalid value for header '{name}': control characters are not allowed"
            )));
        }
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| {
            AppError::Usage("invalid header name: use an HTTP token such as X-Name".into())
        })?;
        let value = HeaderValue::from_str(value).map_err(|_| {
            AppError::Usage(format!(
                "invalid value for header '{name}': not a valid HTTP header value"
            ))
        })?;
        if name.as_str() == "content-type" {
            content_types += 1;
        }
        out.push((name, value));
    }
    if content_types > 1 {
        return Err(AppError::Usage(
            "duplicate Content-Type header: pass it once".into(),
        ));
    }
    Ok(out)
}

fn resolve_path(
    template: &str,
    repo_arg: Option<&str>,
    host: &crate::context::ResolvedHost,
) -> Result<String, AppError> {
    let needs = placeholder_needs(template);
    let repo = if needs.owner_repo {
        Some(crate::context::resolve_repo(repo_arg, host)?)
    } else {
        None
    };
    let branch = if needs.branch {
        Some(current_branch()?)
    } else {
        None
    };
    let values = PathPlaceholders {
        owner: repo.as_ref().map(|ctx| ctx.owner.as_str()),
        repo: repo.as_ref().map(|ctx| ctx.name.as_str()),
        branch: branch.as_deref(),
    };
    resolve_api_path(template, &values).map_err(AppError::Usage)
}

fn current_branch() -> Result<String, AppError> {
    let output = crate::git::command()
        .args(["symbolic-ref", "--short", "-q", "HEAD"])
        .output()
        .map_err(|e| AppError::Other(format!("could not run git: {e}")))?;
    if !output.status.success() {
        return Err(AppError::Usage(
            "path placeholder {branch} requires a checked-out git branch".into(),
        ));
    }
    let branch = String::from_utf8(output.stdout)
        .map_err(|_| AppError::Other("current git branch name is not UTF-8".into()))?;
    let branch = branch.trim().to_string();
    if branch.is_empty() || branch == "HEAD" {
        return Err(AppError::Usage(
            "path placeholder {branch} requires a checked-out git branch".into(),
        ));
    }
    Ok(branch)
}

/// Append `key=value` pairs as percent-encoded query parameters.
fn append_query(path: &mut String, fields: &[(String, String)]) {
    use url::form_urlencoded::Serializer;
    let mut serializer = Serializer::new(String::new());
    for (key, value) in fields {
        serializer.append_pair(key, value);
    }
    let query = serializer.finish();
    let separator = if path.contains('?') { '&' } else { '?' };
    path.push(separator);
    path.push_str(&query);
}

fn read_json_body(file: &str) -> Result<Value, AppError> {
    let text = super::read_input(file, "request body")?;
    serde_json::from_str(super::strip_bom(&text))
        .map_err(|e| AppError::Other(format!("invalid JSON in {file}: {e}")))
}

fn map_pagination_error(error: ApiPaginationError) -> AppError {
    match error {
        ApiPaginationError::Client(error) => AppError::Client(error),
        other => AppError::Other(other.to_string()),
    }
}

fn render_paginated(args: &ApiArgs, cli: &Cli, pagination: ApiPagination) -> Result<(), AppError> {
    if args.silent {
        return Ok(());
    }
    let value = if args.slurp {
        Value::Array(pagination.pages.into_iter().map(Value::Array).collect())
    } else {
        Value::Array(pagination.items)
    };
    if let Some(expression) = &cli.jq {
        let bytes = serde_json::to_vec(&value)
            .map_err(|e| AppError::Other(format!("could not encode JSON: {e}")))?;
        api_jq(cli, expression, args.jq_raw, &bytes)?;
    } else {
        super::show(cli, &value);
    }
    Ok(())
}

fn render_cached(args: &ApiArgs, cli: &Cli, body: &[u8]) -> Result<(), AppError> {
    if args.silent {
        return Ok(());
    }
    output_body(args, cli, body)
}

fn render_response(args: &ApiArgs, cli: &Cli, response: &ApiResponse) -> Result<(), AppError> {
    if args.include {
        let mut out = Vec::new();
        append_status_headers(&mut out, response);
        if !args.silent {
            out.extend_from_slice(&response.body);
        }
        output::print_bytes(&out);
        return Ok(());
    }
    if args.silent {
        return Ok(());
    }
    output_body(args, cli, &response.body)
}

fn append_status_headers(out: &mut Vec<u8>, response: &ApiResponse) {
    let version = match response.version {
        Version::HTTP_09 => "HTTP/0.9",
        Version::HTTP_10 => "HTTP/1.0",
        Version::HTTP_11 => "HTTP/1.1",
        Version::HTTP_2 => "HTTP/2",
        Version::HTTP_3 => "HTTP/3",
        _ => "HTTP/1.1",
    };
    out.extend_from_slice(version.as_bytes());
    out.push(b' ');
    out.extend_from_slice(response.status.as_u16().to_string().as_bytes());
    if let Some(reason) = response.status.canonical_reason() {
        out.push(b' ');
        out.extend_from_slice(reason.as_bytes());
    }
    out.extend_from_slice(b"\r\n");
    for (name, value) in response.headers.iter() {
        out.extend_from_slice(name.as_str().as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(value.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"\r\n");
}

fn output_body(args: &ApiArgs, cli: &Cli, bytes: &[u8]) -> Result<(), AppError> {
    if let Some(expression) = &cli.jq {
        api_jq(cli, expression, args.jq_raw, bytes)?;
    } else if cli.structured() {
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(bytes)
                .map_err(|_| AppError::Other("--json/--template requires a JSON response".into()))?
        };
        super::show(cli, &value);
    } else {
        output::print_bytes(bytes);
    }
    Ok(())
}

/// Keep the original API bytes for bare --jq, project fields first if requested.
fn api_jq(cli: &Cli, expression: &str, raw: bool, bytes: &[u8]) -> Result<(), AppError> {
    if cli.list_fields
        || cli
            .output_fields
            .as_deref()
            .is_some_and(output::fields_is_discovery)
    {
        let value = serde_json::from_slice::<Value>(bytes)
            .map_err(|_| AppError::Other("--jq requires a JSON response".into()))?;
        let paths = Value::Array(
            output::discover_fields(&value)
                .into_iter()
                .map(Value::String)
                .collect(),
        );
        let projected = serde_json::to_vec(&paths)
            .map_err(|e| AppError::Other(format!("could not encode JSON: {e}")))?;
        return output::run_jq(expression, raw, &projected);
    }
    let Some(fields) = &cli.output_fields else {
        return output::run_jq(expression, raw, bytes);
    };
    let fields = output::parse_fields(fields).map_err(AppError::Usage)?;
    let value = serde_json::from_slice(bytes)
        .map_err(|_| AppError::Other("--jq requires a JSON response".into()))?;
    let projected = output::project_fields_result(&value, &fields, cli.strict_fields)?;
    let projected = serde_json::to_vec(&projected)
        .map_err(|e| AppError::Other(format!("could not encode JSON: {e}")))?;
    output::run_jq(expression, raw, &projected)
}
