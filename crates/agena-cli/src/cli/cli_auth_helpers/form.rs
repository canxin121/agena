use std::{
    collections::BTreeMap,
    io::{self, IsTerminal, Write as _},
};

use agena_plugin_contracts::{SettingsContract, SettingsNode, SettingsNodeKind};
use serde_json::Value;

use super::{AppError, LoginArgs};

type Values = BTreeMap<String, Value>;

pub(super) struct LoginInputs<'a> {
    flags: BTreeMap<&'a str, &'a str>,
    api_key: Option<&'a str>,
}

impl<'a> LoginInputs<'a> {
    pub(super) fn new(args: &'a LoginArgs) -> Self {
        let mut flags: BTreeMap<_, _> = args
            .config
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        for (key, value) in [
            ("instance_url", args.instance_url.as_deref()),
            ("enterprise_domain", args.enterprise_domain.as_deref()),
        ] {
            if let Some(value) = value {
                flags.insert(key, value);
            }
        }
        Self {
            flags,
            api_key: args.api_key.as_deref(),
        }
    }

    pub(super) fn config(&self, schema: &SettingsContract) -> Result<Values, AppError> {
        let mut config = self.flag_values(schema)?;
        if let Some(fields) = form_fields(schema, &config) {
            for field in fields.iter().filter(|field| field.required) {
                if !has_hidden_input(field)
                    && let Some(default) = explicit_default(schema, field)
                {
                    config
                        .entry(field.id.clone())
                        .or_insert_with(|| default.clone());
                }
            }
        }
        validate_values(schema, &config)?;
        Ok(config)
    }

    pub(super) async fn start_form(
        &self,
        schema: Option<&SettingsContract>,
    ) -> Result<Values, AppError> {
        let Some(schema) = schema else {
            return Ok(Values::new());
        };
        let values = self.form_values(schema)?;
        match validate_values(schema, &values) {
            Ok(()) => Ok(values),
            Err(_) => complete_form(schema, values).await,
        }
    }

    pub(super) async fn prompt_form(&self, schema: &SettingsContract) -> Result<Values, AppError> {
        let values = self.form_values(schema)?;
        if self.api_key.is_some()
            && form_fields(schema, &values)
                .and_then(api_key_field)
                .is_some()
            && validate_values(schema, &values).is_ok()
        {
            return Ok(values);
        }
        complete_form(schema, values).await
    }

    fn form_values(&self, schema: &SettingsContract) -> Result<Values, AppError> {
        let mut values = self.flag_values(schema)?;
        if let Some(fields) = form_fields(schema, &values) {
            for field in fields {
                if let Some(default) = explicit_default(schema, field) {
                    values
                        .entry(field.id.clone())
                        .or_insert_with(|| default.clone());
                }
            }
            if let Some(key) = self.api_key
                && let Some(field) = api_key_field(fields)
            {
                values.insert(field.id.clone(), Value::String(key.to_owned()));
            }
        }
        Ok(values)
    }

    fn flag_values(&self, schema: &SettingsContract) -> Result<Values, AppError> {
        let mut values = Values::new();
        if schema.root.sensitive || schema.root.secret {
            return Ok(values);
        }
        match &schema.root.kind {
            SettingsNodeKind::TaggedVariant {
                discriminator,
                variants,
            } => {
                let Some(tag) = self.flags.get(discriminator.as_str()) else {
                    return Ok(values);
                };
                let json_tag = serde_json::from_str::<Value>(tag).ok();
                let variant = variants.iter().find(|variant| {
                    variant.tag.as_str() == Some(*tag) || json_tag.as_ref() == Some(&variant.tag)
                });
                let variant = variant.ok_or_else(|| {
                    AppError::Config(format!("invalid value for {discriminator}"))
                })?;
                values.insert(discriminator.clone(), variant.tag.clone());
            }
            SettingsNodeKind::Record { value } => {
                return self
                    .flags
                    .iter()
                    .map(|(&key, &input)| {
                        Ok((key.to_owned(), parse_flag_value(value, key, input)?))
                    })
                    .collect();
            }
            SettingsNodeKind::Json { .. } => {
                return Ok(self
                    .flags
                    .iter()
                    .map(|(&key, &input)| {
                        let value = serde_json::from_str(input)
                            .unwrap_or_else(|_| Value::String(input.to_owned()));
                        (key.to_owned(), value)
                    })
                    .collect());
            }
            _ => {}
        }

        if let Some(fields) = form_fields(schema, &values) {
            for field in fields {
                if let Some(input) = self.flags.get(field.id.as_str()) {
                    values.insert(field.id.clone(), parse_flag_value(field, &field.id, input)?);
                }
            }
        }
        Ok(values)
    }
}

fn form_fields<'a>(schema: &'a SettingsContract, values: &Values) -> Option<&'a [SettingsNode]> {
    match &schema.root.kind {
        SettingsNodeKind::Object { fields } => Some(fields),
        SettingsNodeKind::TaggedVariant {
            discriminator,
            variants,
        } => {
            let tag = values.get(discriminator)?;
            variants
                .iter()
                .find(|variant| &variant.tag == tag)
                .map(|variant| variant.fields.as_slice())
        }
        _ => None,
    }
}

fn explicit_default<'a>(
    schema: &'a SettingsContract,
    field: &'a SettingsNode,
) -> Option<&'a Value> {
    schema
        .root
        .default
        .as_ref()
        .and_then(|value| value.get(&field.id))
        .or(field.default.as_ref())
}

fn api_key_field(fields: &[SettingsNode]) -> Option<&SettingsNode> {
    let secrets: Vec<_> = fields
        .iter()
        .filter(|field| {
            (field.sensitive || field.secret)
                && matches!(
                    field.kind,
                    SettingsNodeKind::Text | SettingsNodeKind::Json { .. }
                )
        })
        .collect();
    if let [field] = secrets.as_slice() {
        return Some(field);
    }
    if let Some(field) = secrets.iter().find(|field| field.id == "api_key") {
        return Some(field);
    }
    let mut required = secrets.into_iter().filter(|field| field.required);
    let field = required.next()?;
    required.next().is_none().then_some(field)
}

fn has_hidden_input(field: &SettingsNode) -> bool {
    field.sensitive
        || field.secret
        || match &field.kind {
            SettingsNodeKind::SecretReference => true,
            SettingsNodeKind::Object { fields } => fields.iter().any(has_hidden_input),
            SettingsNodeKind::List { item } | SettingsNodeKind::Record { value: item } => {
                has_hidden_input(item)
            }
            SettingsNodeKind::TaggedVariant { variants, .. } => variants
                .iter()
                .flat_map(|variant| &variant.fields)
                .any(has_hidden_input),
            _ => false,
        }
}

fn parse_flag_value(field: &SettingsNode, key: &str, input: &str) -> Result<Value, AppError> {
    if has_hidden_input(field) && !matches!(field.kind, SettingsNodeKind::SecretReference) {
        return Err(AppError::Config(format!(
            "enter {key} at the login prompt instead of using --config"
        )));
    }
    parse_value(field, input)
}

fn parse_value(field: &SettingsNode, input: &str) -> Result<Value, AppError> {
    match &field.kind {
        SettingsNodeKind::Text
        | SettingsNodeKind::SecretReference
        | SettingsNodeKind::Path { .. }
        | SettingsNodeKind::Url
        | SettingsNodeKind::Duration => Ok(Value::String(input.to_owned())),
        _ => SettingsContract::new(field.clone())
            .parse_shorthand(input)
            .map_err(|_| AppError::Config(format!("invalid value for {}", field.title))),
    }
}

fn validate_values(schema: &SettingsContract, values: &Values) -> Result<(), AppError> {
    schema
        .validate_value(&serde_json::to_value(values)?)
        .map_err(|error| AppError::Config(format!("invalid {}: {error}", schema.root.title)))
}

async fn complete_form(schema: &SettingsContract, mut values: Values) -> Result<Values, AppError> {
    if let Some(fields) = form_fields(schema, &values) {
        for field in fields {
            if values.contains_key(&field.id) {
                continue;
            }
            if !field.description.is_empty() {
                eprintln!("{}", field.description);
            }
            let optional = if field.required { "" } else { " (optional)" };
            let prompt = format!("{}{optional}", field.title);
            let hidden = schema.root.sensitive || schema.root.secret || has_hidden_input(field);
            match prompt_input(&prompt, hidden).await? {
                Some(input) if !input.is_empty() => {
                    values.insert(field.id.clone(), parse_value(field, &input)?);
                }
                _ if field.required => {
                    return Err(AppError::Config(format!("{} is required", field.title)));
                }
                _ => {}
            }
        }
    } else if values.is_empty() || validate_values(schema, &values).is_err() {
        let prompt = format!("{} (JSON object)", schema.root.title);
        let input = prompt_input(&prompt, has_hidden_input(&schema.root))
            .await?
            .ok_or_else(|| AppError::Config("no login form input received".to_owned()))?;
        let entries: Values = serde_json::from_str(&input)
            .map_err(|_| AppError::Config("login form input must be a JSON object".to_owned()))?;
        values.extend(entries);
    }
    validate_values(schema, &values)?;
    Ok(values)
}

pub(super) async fn prompt_input(prompt: &str, hidden: bool) -> Result<Option<String>, AppError> {
    let _terminal_mode = (hidden && io::stdin().is_terminal())
        .then(HiddenInput::new)
        .transpose()?;
    {
        let mut stderr = io::stderr().lock();
        write!(stderr, "{prompt}: ")?;
        stderr.flush()?;
    }
    let (sender, receiver) = tokio::sync::oneshot::channel();
    // A pending stdin read must allow the CLI to restore echo and exit on cancellation.
    std::thread::Builder::new()
        .name("agena-auth-input".to_owned())
        .spawn(move || {
            let mut input = String::new();
            let result = io::stdin().read_line(&mut input).map(|length| {
                (length > 0).then(|| input.trim_end_matches(['\r', '\n']).to_owned())
            });
            let _ = sender.send(result);
        })?;

    receiver
        .await
        .map_err(|_| io::Error::other("login input reader stopped"))?
        .map_err(AppError::from)
}

struct HiddenInput(terminal_echo::Mode);

impl HiddenInput {
    fn new() -> Result<Self, AppError> {
        terminal_echo::disable().map(Self).map_err(|error| {
            AppError::Io(io::Error::new(
                error.kind(),
                format!("could not disable terminal echo for hidden login input: {error}"),
            ))
        })
    }
}

impl Drop for HiddenInput {
    fn drop(&mut self) {
        let _ = terminal_echo::restore(&self.0);
        let _ = writeln!(io::stderr());
    }
}

#[cfg(not(windows))]
mod terminal_echo {
    use std::{
        io,
        process::{Command, Stdio},
    };

    pub(super) type Mode = String;

    pub(super) fn disable() -> io::Result<Mode> {
        let mode = String::from_utf8(stty("-g")?)
            .map_err(|_| io::Error::other("could not read terminal mode"))?;
        let mode = mode.trim().to_owned();
        if let Err(error) = stty("-echo") {
            let _ = restore(&mode);
            return Err(error);
        }
        Ok(mode)
    }

    pub(super) fn restore(mode: &Mode) -> io::Result<()> {
        stty(mode).map(|_| ())
    }

    fn stty(argument: &str) -> io::Result<Vec<u8>> {
        let output = Command::new("stty")
            .arg(argument)
            .stdin(Stdio::inherit())
            .stderr(Stdio::null())
            .output()?;
        if !output.status.success() {
            return Err(io::Error::other("stty could not change the terminal mode"));
        }
        Ok(output.stdout)
    }
}

#[cfg(windows)]
mod terminal_echo {
    use std::{
        io,
        os::windows::io::{AsRawHandle as _, RawHandle},
    };

    pub(super) type Mode = u32;
    const ENABLE_ECHO_INPUT: Mode = 0x0004;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        #[link_name = "GetConsoleMode"]
        fn get_console_mode(console: RawHandle, mode: *mut Mode) -> i32;
        #[link_name = "SetConsoleMode"]
        fn set_console_mode(console: RawHandle, mode: Mode) -> i32;
    }

    pub(super) fn disable() -> io::Result<Mode> {
        let mut mode = 0;
        // SAFETY: Stdin supplies the console handle and mode is writable.
        if unsafe { get_console_mode(io::stdin().as_raw_handle(), &mut mode) } == 0 {
            return Err(io::Error::last_os_error());
        }
        restore(&(mode & !ENABLE_ECHO_INPUT))?;
        Ok(mode)
    }

    pub(super) fn restore(mode: &Mode) -> io::Result<()> {
        // SAFETY: Stdin supplies the console handle and mode has the Win32 DWORD type.
        if unsafe { set_console_mode(io::stdin().as_raw_handle(), *mode) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}
