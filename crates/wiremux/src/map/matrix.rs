//! Private model-id encode policy.
//!
//! An id with no contract row keeps the default encode. Gap rows record
//! a future contract and are not live policy.

/// One matcher. Columns this matcher does not own stay `None`.
/// `None` means this row does not speak, not "force the default".
#[derive(Clone, Copy, Debug)]
pub(crate) struct MatrixRow {
    pub stem: &'static str,
    /// Doc and probe columns are read by tests, not by encode.
    #[cfg_attr(not(test), allow(dead_code))]
    pub doc_name: &'static str,
    /// Sort key for CONSUME prose. Lower comes first.
    #[cfg_attr(not(test), allow(dead_code))]
    pub doc_order: u8,
    /// When false, `doc_name` is omitted from the CONSUME thinking sentence.
    #[cfg_attr(not(test), allow(dead_code))]
    pub consume: bool,
    pub norm: IdNorm,
    pub kind: MatchKind,
    pub messages: MessagesColumns,
    pub chat_stop: Option<ChatStop>,
    pub gpt5_sampling: Option<Gpt5Sampling>,
    pub chat_max_tokens: Option<ChatMaxTokens>,
    pub gemini_thinking: Option<GeminiThinking>,
    /// `None`: this row does not speak. Resolved default is allow `xhigh`.
    pub gemini_xhigh: Option<GeminiXHigh>,
    pub status: RowStatus,
    /// Closed issues this row records. Not looked up on GitHub.
    #[cfg_attr(not(test), allow(dead_code))]
    pub tracks: &'static [u32],
    /// Ids the encode test must hit besides the generated probes.
    #[cfg_attr(not(test), allow(dead_code))]
    pub extra_probes: &'static [&'static str],
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct MessagesColumns {
    pub requested: Option<RequestedThinking>,
    pub disabled: Option<DisabledThinking>,
    pub tool: Option<ToolChoicePolicy>,
    /// `None`: this row does not speak. Resolved default is `Keep`.
    pub sampling: Option<MessagesSampling>,
    /// `None`: this row does not speak. Resolved default is `PassThrough`.
    pub effort: Option<MessagesEffort>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MessagesSampling {
    Keep,
    /// Drop set `temperature`, `top_p`, and `top_k`.
    Reject,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MessagesEffort {
    PassThrough,
    /// Trimmed effort equal to `xhigh` in ASCII case-insensitive compare
    /// is written as `max` when effort is written.
    XHighToMax,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RequestedThinking {
    /// `{"type":"enabled","budget_tokens":N}`. Default when no row speaks.
    EnabledBudget,
    /// `{"type":"adaptive"}`, no `budget_tokens`.
    /// Loss detail [`MODEL_REJECTS_ENABLED_THINKING`].
    AdaptiveRejectManual,
    /// Same JSON as [`RequestedThinking::AdaptiveRejectManual`].
    /// Loss detail [`MODEL_SHOULD_USE_ADAPTIVE_THINKING`] only.
    AdaptiveDeprecatedBudget,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DisabledThinking {
    /// `{"type":"disabled"}`. Drop effort with `thinking disabled`.
    WriteDisabled,
    /// No `thinking` key. Drop `sampling.include_thoughts` with
    /// [`MODEL_REJECTS_DISABLED_THINKING`]. Keep `output_config.effort`.
    Omit,
    /// `{"type":"between_tools"}`. Keep `output_config.effort`, including `xhigh`.
    BetweenTools,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolChoicePolicy {
    Keep,
    /// `tool` and `any` become `auto`. Name removed.
    /// Degrade detail [`MODEL_FORCES_TOOL_CHOICE_AUTO`].
    ForceAuto,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChatStop {
    Send,
    /// Drop `stop` only.
    Drop,
    /// Drop `stop`, `presence_penalty`, and `frequency_penalty` together.
    DropWithPenalties,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Gpt5Sampling {
    Allow,
    Always,
    UnlessEffortNone,
}

/// Which gpt-5 sampling field a loss line names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Gpt5SamplingLoss {
    Temperature,
    TopP,
    /// Chat `logprobs` and Chat `top_logprobs`.
    Logprobs,
    /// Responses `top_logprobs` only.
    TopLogprobs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChatMaxTokens {
    Classic,
    MaxCompletion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GeminiThinking {
    BudgetNotLevel,
    LevelDropsBudget,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GeminiXHigh {
    Allow,
    Drop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RowStatus {
    Contract,
    /// `issue` is a wiremuxhq/wiremux issue number. Zero fails the test.
    #[cfg_attr(not(test), allow(dead_code))]
    Gap {
        #[cfg_attr(not(test), allow(dead_code))]
        issue: u32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IdNorm {
    /// `messages_model_stem`: `/` leaf, lower, one `anthropic.`, cut at `@`.
    Messages,
    /// `openai_model_leaf` plus ASCII lower. No `anthropic.` strip. No `@` cut.
    OpenAiLeaf,
    /// OpenAI leaf, trim, cut at `:`, ASCII lower. Then the generation test.
    GeminiLeaf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MatchKind {
    /// `id == stem`, or `id` starts with `stem` + `-`.
    HyphenFamily,
    /// `id == stem` only. Bare `gpt-5`. Not a prefix.
    Exact,
    /// `id.starts_with(prefix)`. `gpt-5-20` and max-completion `gpt-5`.
    RawPrefix { prefix: &'static str },
    /// Hyphen family `stem`, then exclude `id.starts_with(except)`.
    /// Chat stop for `o3` / `o3-mini`: `except` is `o3-mini`.
    HyphenFamilyExcept { except: &'static str },
    /// Digits after `gemini-` are exactly `digits`, and the next character
    /// is the end, `-`, or `.`. `gemini-2pro` does not match generation `2`.
    GeminiGeneration { digits: &'static str },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MessagesPolicy {
    pub requested: RequestedThinking,
    pub disabled: DisabledThinking,
    pub tool: ToolChoicePolicy,
    pub sampling: MessagesSampling,
    pub effort: MessagesEffort,
}

pub(crate) const MODEL_REJECTS_ENABLED_THINKING: &str = "model rejects thinking.type enabled";
pub(crate) const MODEL_SHOULD_USE_ADAPTIVE_THINKING: &str = "model should use adaptive thinking";
pub(crate) const MODEL_REJECTS_DISABLED_THINKING: &str = "model rejects thinking.type disabled";
pub(crate) const MODEL_FORCES_TOOL_CHOICE_AUTO: &str = "model forces tool_choice auto";
pub(crate) const MODEL_REJECTS_TEMPERATURE: &str = "model rejects temperature";
pub(crate) const MODEL_REJECTS_TOP_P: &str = "model rejects top_p";
pub(crate) const MODEL_REJECTS_TOP_K: &str = "model rejects top_k";
pub(crate) const MODEL_REJECTS_EFFORT_XHIGH: &str = "model rejects effort xhigh";
pub(crate) const MODEL_REJECTS_TEMPERATURE_UNLESS_EFFORT_NONE: &str =
    "model rejects temperature unless effort is none";
pub(crate) const MODEL_REJECTS_TOP_P_UNLESS_EFFORT_NONE: &str =
    "model rejects top_p unless effort is none";
pub(crate) const MODEL_REJECTS_LOGPROBS: &str = "model rejects logprobs";
pub(crate) const MODEL_REJECTS_LOGPROBS_UNLESS_EFFORT_NONE: &str =
    "model rejects logprobs unless effort is none";
pub(crate) const MODEL_REJECTS_TOP_LOGPROBS: &str = "model rejects top_logprobs";
pub(crate) const MODEL_REJECTS_TOP_LOGPROBS_UNLESS_EFFORT_NONE: &str =
    "model rejects top_logprobs unless effort is none";
pub(crate) const MODEL_REJECTS_STOP: &str = "model rejects stop";
pub(crate) const MODEL_REJECTS_PRESENCE_PENALTY: &str = "model rejects presence_penalty";
pub(crate) const MODEL_REJECTS_FREQUENCY_PENALTY: &str = "model rejects frequency_penalty";
pub(crate) const MODEL_REJECTS_THINKING_LEVEL_XHIGH: &str = "model rejects thinkingLevel xhigh";
pub(crate) const BETWEEN_TOOLS_OMITS_BUDGET: &str = "between_tools omits thinking budget";

pub(crate) enum EffortWrite<'a> {
    AsIs(&'a str),
    MaxForXHigh,
}

pub(crate) fn messages_effort_write<'a>(
    policy: MessagesEffort,
    effort: &'a str,
) -> EffortWrite<'a> {
    let trimmed = effort.trim();
    if policy == MessagesEffort::XHighToMax && trimmed.eq_ignore_ascii_case("xhigh") {
        EffortWrite::MaxForXHigh
    } else {
        EffortWrite::AsIs(trimmed)
    }
}

pub(crate) const GEMINI_THINKING_LEVELS: &[&str] = &["low", "medium", "high", "minimal", "xhigh"];

#[cfg(test)]
pub(crate) const NOT_MODEL_GATES: &[&str] = &[
    "Converse thoughtSignature has no Converse slot (#848). No IR field.",
    "Responses cache breakpoints (#841, #851) are not model-id gates.",
    "Messages short retention (#854) is not a model-id gate.",
];

#[cfg(test)]
pub(crate) const NON_MATCHES: &[&str] = &[
    "claude-fable-50",
    "myclaude-fable-5",
    "claude-mythos-preview",
    "claude-opus-4-70",
    "sxs-claude-opus-4-70",
    "myclaude-opus-4-7",
    "claude-opus-4-60",
    "claude-opus-4-5",
    "claude-sonnet-4-5",
    "claude-haiku-4-5",
    "claude-haiku-4-5-20251001",
    "claude-haiku-50",
    "claude-haiku-5",
    "claude-haiku-5-50",
    "myclaude-opus-5-6",
    "myclaude-sonnet-5-6",
    "myclaude-fable-5-2",
    "claude-opus-4-6extra",
    "claude-sonnet-4-6extra",
];

#[cfg(test)]
pub(crate) const SHORTER_ROW_IDS: &[(&str, &str)] = &[
    ("claude-opus-5-50", "claude-opus-5"),
    ("claude-sonnet-5-50", "claude-sonnet-5"),
    ("claude-fable-5-10", "claude-fable-5"),
    ("claude-fable-5-1extra", "claude-fable-5"),
    ("claude-mythos-5-10", "claude-mythos-5"),
    ("claude-opus-5-6extra", "claude-opus-5"),
];

fn messages_model_stem(model: &str) -> String {
    let segment = model.rsplit('/').next().unwrap_or(model).trim();
    let mut id = segment.to_ascii_lowercase();
    if let Some(rest) = anthropic_provider_rest(&id) {
        id = rest.to_string();
    }
    if let Some((stem, _)) = id.split_once('@') {
        id = stem.trim().to_string();
    }
    id
}

/// One `anthropic.` provider marker, or one region label in front of it.
fn anthropic_provider_rest(id: &str) -> Option<&str> {
    let (prefix, rest) = id.split_once("anthropic.")?;
    if prefix.is_empty() {
        return Some(rest);
    }
    let region = prefix.strip_suffix('.')?;
    if region.is_empty() || region.contains('.') {
        return None;
    }
    Some(rest)
}

fn normalize(norm: IdNorm, model: &str) -> String {
    match norm {
        IdNorm::Messages => messages_model_stem(model),
        IdNorm::OpenAiLeaf => super::openai_model_leaf(model).to_ascii_lowercase(),
        IdNorm::GeminiLeaf => {
            let leaf = super::openai_model_leaf(model).trim();
            let cut = leaf.split(':').next().unwrap_or(leaf);
            cut.to_ascii_lowercase()
        }
    }
}

fn hyphen_family(id: &str, stem: &str) -> bool {
    id == stem
        || id
            .strip_prefix(stem)
            .is_some_and(|rest| rest.starts_with('-'))
}

fn gemini_generation_is(id: &str, digits: &str) -> bool {
    let Some(rest) = id.strip_prefix("gemini-") else {
        return false;
    };
    let got_len = rest.chars().take_while(|c| c.is_ascii_digit()).count();
    if got_len == 0 {
        return false;
    }
    let (got, after) = rest.split_at(got_len);
    let generation = after.is_empty() || after.starts_with('-') || after.starts_with('.');
    generation && got == digits
}

fn kind_matches(kind: MatchKind, stem: &str, id: &str) -> bool {
    match kind {
        MatchKind::HyphenFamily => hyphen_family(id, stem),
        MatchKind::Exact => id == stem,
        MatchKind::RawPrefix { prefix } => id.starts_with(prefix),
        MatchKind::HyphenFamilyExcept { except } => {
            hyphen_family(id, stem) && !id.starts_with(except)
        }
        MatchKind::GeminiGeneration { digits } => gemini_generation_is(id, digits),
    }
}

fn row_matches(row: &MatrixRow, model: &str) -> bool {
    let id = normalize(row.norm, model);
    super::model_id_matches_at_hyphen_boundary(&id, |candidate| {
        kind_matches(row.kind, row.stem, candidate)
    })
}

fn resolve<T, F>(rows: &[MatrixRow], model: &str, pick: F) -> Option<T>
where
    T: Copy,
    F: Fn(&MatrixRow) -> Option<T>,
{
    let mut best_len = 0;
    let mut best: Option<T> = None;
    for row in rows {
        if matches!(row.status, RowStatus::Gap { .. }) {
            continue;
        }
        let Some(value) = pick(row) else {
            continue;
        };
        if !row_matches(row, model) {
            continue;
        }
        let len = row.stem.len();
        // A longer stem wins. Equal length keeps the earlier row so a
        // request still encodes when two contract rows match.
        if best.is_none() || len > best_len {
            best = Some(value);
            best_len = len;
        }
    }
    best
}

pub(crate) fn messages_policy(model: &str) -> MessagesPolicy {
    messages_policy_from(MATRIX, model)
}

pub(crate) fn messages_policy_from(rows: &[MatrixRow], model: &str) -> MessagesPolicy {
    MessagesPolicy {
        requested: resolve(rows, model, |row| row.messages.requested)
            .unwrap_or(RequestedThinking::EnabledBudget),
        disabled: resolve(rows, model, |row| row.messages.disabled)
            .unwrap_or(DisabledThinking::WriteDisabled),
        tool: resolve(rows, model, |row| row.messages.tool).unwrap_or(ToolChoicePolicy::Keep),
        sampling: resolve(rows, model, |row| row.messages.sampling)
            .unwrap_or(MessagesSampling::Keep),
        effort: resolve(rows, model, |row| row.messages.effort)
            .unwrap_or(MessagesEffort::PassThrough),
    }
}

pub(crate) fn chat_stop_from_rows(rows: &[MatrixRow], model: &str) -> ChatStop {
    resolve(rows, model, |row| row.chat_stop).unwrap_or(ChatStop::Send)
}

/// Chat Completions `stop`, and for [`ChatStop::DropWithPenalties`] the two
/// penalty fields as well.
///
/// The leaf test also applies to a suffix that starts after `-`.
/// `o3-mini` is not in the o3 drop, including `sxs-o3-mini`.
pub(crate) fn chat_stop_policy(model: &str) -> ChatStop {
    chat_stop_from_rows(MATRIX, model)
}

pub(crate) fn gpt5_sampling_from_rows(rows: &[MatrixRow], model: &str) -> Gpt5Sampling {
    resolve(rows, model, |row| row.gpt5_sampling).unwrap_or(Gpt5Sampling::Allow)
}

/// Effort rule for Responses temperature, top_p, and logprobs, and for
/// Chat logprobs.
///
/// [`Gpt5Sampling::Always`] rejects them.
/// [`Gpt5Sampling::UnlessEffortNone`] rejects them only when reasoning
/// effort is set to something other than none. Unset effort does not reject.
///
/// Chat temperature and top_p are not this predicate. Every max-completion
/// id drops them, including when effort is none or unset.
///
/// The leaf test also applies to a suffix that starts after `-`.
pub(crate) fn gpt5_sampling_params_rejected(model: &str, effort: Option<&str>) -> bool {
    match gpt5_sampling_from_rows(MATRIX, model) {
        Gpt5Sampling::Allow => false,
        Gpt5Sampling::Always => true,
        Gpt5Sampling::UnlessEffortNone => {
            match effort.map(str::trim).filter(|text| !text.is_empty()) {
                Some(text) => !text.eq_ignore_ascii_case("none"),
                None => false,
            }
        }
    }
}

/// Loss line for a rejected gpt-5 sampling field.
///
/// [`Gpt5Sampling::Always`] does not say effort none keeps the field.
/// [`Gpt5Sampling::UnlessEffortNone`] does. Responses `top_logprobs` names
/// that key. Chat logprobs, including Chat `top_logprobs`, use [`Gpt5SamplingLoss::Logprobs`].
pub(crate) fn gpt5_sampling_loss_detail(model: &str, field: Gpt5SamplingLoss) -> &'static str {
    match (gpt5_sampling_from_rows(MATRIX, model), field) {
        (Gpt5Sampling::Always, Gpt5SamplingLoss::Temperature) => MODEL_REJECTS_TEMPERATURE,
        (Gpt5Sampling::Always, Gpt5SamplingLoss::TopP) => MODEL_REJECTS_TOP_P,
        (Gpt5Sampling::Always, Gpt5SamplingLoss::Logprobs) => MODEL_REJECTS_LOGPROBS,
        (Gpt5Sampling::Always, Gpt5SamplingLoss::TopLogprobs) => MODEL_REJECTS_TOP_LOGPROBS,
        (Gpt5Sampling::UnlessEffortNone | Gpt5Sampling::Allow, Gpt5SamplingLoss::Temperature) => {
            MODEL_REJECTS_TEMPERATURE_UNLESS_EFFORT_NONE
        }
        (Gpt5Sampling::UnlessEffortNone | Gpt5Sampling::Allow, Gpt5SamplingLoss::TopP) => {
            MODEL_REJECTS_TOP_P_UNLESS_EFFORT_NONE
        }
        (Gpt5Sampling::UnlessEffortNone | Gpt5Sampling::Allow, Gpt5SamplingLoss::Logprobs) => {
            MODEL_REJECTS_LOGPROBS_UNLESS_EFFORT_NONE
        }
        (Gpt5Sampling::UnlessEffortNone | Gpt5Sampling::Allow, Gpt5SamplingLoss::TopLogprobs) => {
            MODEL_REJECTS_TOP_LOGPROBS_UNLESS_EFFORT_NONE
        }
    }
}

pub(crate) fn chat_max_tokens_from_rows(rows: &[MatrixRow], model: &str) -> ChatMaxTokens {
    resolve(rows, model, |row| row.chat_max_tokens).unwrap_or(ChatMaxTokens::Classic)
}

pub(crate) fn chat_uses_max_completion_tokens(model: &str) -> bool {
    chat_max_tokens_from_rows(MATRIX, model) == ChatMaxTokens::MaxCompletion
}

pub(crate) fn gemini_budget_only_from_rows(rows: &[MatrixRow], model: &str) -> bool {
    resolve(rows, model, |row| row.gemini_thinking).unwrap_or(GeminiThinking::LevelDropsBudget)
        == GeminiThinking::BudgetNotLevel
}

pub(crate) fn gemini_thinking_budget_only(model: &str) -> bool {
    gemini_budget_only_from_rows(MATRIX, model)
}

/// Drop `thinkingLevel` when the trimmed effort is `xhigh` or `x-high`.
/// Other levels stay. The default is [`GeminiXHigh::Allow`].
pub(crate) fn gemini_drops_thinking_level_xhigh(model: &str) -> bool {
    resolve(MATRIX, model, |row| row.gemini_xhigh).unwrap_or(GeminiXHigh::Allow)
        == GeminiXHigh::Drop
}

const fn messages_row(
    stem: &'static str,
    doc_name: &'static str,
    doc_order: u8,
    consume: bool,
    requested: RequestedThinking,
    disabled: DisabledThinking,
    tool: ToolChoicePolicy,
) -> MatrixRow {
    MatrixRow {
        stem,
        doc_name,
        doc_order,
        consume,
        norm: IdNorm::Messages,
        kind: MatchKind::HyphenFamily,
        messages: MessagesColumns {
            requested: Some(requested),
            disabled: Some(disabled),
            tool: Some(tool),
            sampling: None,
            effort: None,
        },
        chat_stop: None,
        gpt5_sampling: None,
        chat_max_tokens: None,
        gemini_thinking: None,
        gemini_xhigh: None,
        status: RowStatus::Contract,
        tracks: &[],
        extra_probes: &[],
    }
}

const fn tracked(mut row: MatrixRow, tracks: &'static [u32]) -> MatrixRow {
    row.tracks = tracks;
    row
}

const fn probed(mut row: MatrixRow, extra_probes: &'static [&'static str]) -> MatrixRow {
    row.extra_probes = extra_probes;
    row
}

const fn with_sampling(mut row: MatrixRow, sampling: MessagesSampling) -> MatrixRow {
    row.messages.sampling = Some(sampling);
    row
}

const fn with_effort(mut row: MatrixRow, effort: MessagesEffort) -> MatrixRow {
    row.messages.effort = Some(effort);
    row
}

const fn openai_row(
    stem: &'static str,
    kind: MatchKind,
    chat_stop: Option<ChatStop>,
    gpt5_sampling: Option<Gpt5Sampling>,
    chat_max_tokens: Option<ChatMaxTokens>,
    tracks: &'static [u32],
) -> MatrixRow {
    MatrixRow {
        stem,
        doc_name: stem,
        doc_order: 0,
        consume: false,
        norm: IdNorm::OpenAiLeaf,
        kind,
        messages: MessagesColumns {
            requested: None,
            disabled: None,
            tool: None,
            sampling: None,
            effort: None,
        },
        chat_stop,
        gpt5_sampling,
        chat_max_tokens,
        gemini_thinking: None,
        gemini_xhigh: None,
        status: RowStatus::Contract,
        tracks,
        extra_probes: &[],
    }
}

const fn gemini_budget_row(tracks: &'static [u32]) -> MatrixRow {
    MatrixRow {
        stem: "gemini-2",
        doc_name: "gemini-2",
        doc_order: 0,
        consume: false,
        norm: IdNorm::GeminiLeaf,
        kind: MatchKind::GeminiGeneration { digits: "2" },
        messages: MessagesColumns {
            requested: None,
            disabled: None,
            tool: None,
            sampling: None,
            effort: None,
        },
        chat_stop: None,
        gpt5_sampling: None,
        chat_max_tokens: None,
        gemini_thinking: Some(GeminiThinking::BudgetNotLevel),
        gemini_xhigh: None,
        status: RowStatus::Contract,
        tracks,
        extra_probes: &[],
    }
}

const fn gemini_xhigh_row(stem: &'static str, tracks: &'static [u32]) -> MatrixRow {
    MatrixRow {
        stem,
        doc_name: stem,
        doc_order: 0,
        consume: false,
        norm: IdNorm::GeminiLeaf,
        kind: MatchKind::HyphenFamily,
        messages: MessagesColumns {
            requested: None,
            disabled: None,
            tool: None,
            sampling: None,
            effort: None,
        },
        chat_stop: None,
        gpt5_sampling: None,
        chat_max_tokens: None,
        gemini_thinking: None,
        gemini_xhigh: Some(GeminiXHigh::Drop),
        status: RowStatus::Contract,
        tracks,
        extra_probes: &[],
    }
}

const MATRIX: &[MatrixRow] = &[
    probed(
        tracked(
            with_sampling(
                messages_row(
                    "claude-opus-4-7",
                    "Opus 4.7",
                    1,
                    true,
                    RequestedThinking::AdaptiveRejectManual,
                    DisabledThinking::WriteDisabled,
                    ToolChoicePolicy::Keep,
                ),
                MessagesSampling::Reject,
            ),
            &[823, 872],
        ),
        &["sxs-claude-opus-4-7-20260101"],
    ),
    tracked(
        with_sampling(
            messages_row(
                "claude-opus-4-8",
                "Opus 4.8",
                2,
                true,
                RequestedThinking::AdaptiveRejectManual,
                DisabledThinking::WriteDisabled,
                ToolChoicePolicy::Keep,
            ),
            MessagesSampling::Reject,
        ),
        &[823, 872],
    ),
    tracked(
        with_sampling(
            messages_row(
                "claude-opus-5",
                "Opus 5",
                3,
                true,
                RequestedThinking::AdaptiveRejectManual,
                DisabledThinking::WriteDisabled,
                ToolChoicePolicy::Keep,
            ),
            MessagesSampling::Reject,
        ),
        &[823, 872],
    ),
    tracked(
        with_sampling(
            messages_row(
                "claude-sonnet-5",
                "Sonnet 5",
                4,
                true,
                RequestedThinking::AdaptiveRejectManual,
                DisabledThinking::WriteDisabled,
                ToolChoicePolicy::Keep,
            ),
            MessagesSampling::Reject,
        ),
        &[823, 872],
    ),
    probed(
        tracked(
            with_sampling(
                messages_row(
                    "claude-fable-5",
                    "Fable 5",
                    5,
                    true,
                    RequestedThinking::AdaptiveRejectManual,
                    DisabledThinking::Omit,
                    ToolChoicePolicy::ForceAuto,
                ),
                MessagesSampling::Keep,
            ),
            &[856],
        ),
        &["CLAUDE-FABLE-5"],
    ),
    tracked(
        with_sampling(
            messages_row(
                "claude-mythos-5",
                "Mythos 5",
                6,
                true,
                RequestedThinking::AdaptiveRejectManual,
                DisabledThinking::Omit,
                ToolChoicePolicy::ForceAuto,
            ),
            MessagesSampling::Keep,
        ),
        &[856],
    ),
    tracked(
        with_sampling(
            messages_row(
                "claude-haiku-5-5",
                "Haiku 5.5",
                7,
                true,
                RequestedThinking::AdaptiveRejectManual,
                DisabledThinking::WriteDisabled,
                ToolChoicePolicy::Keep,
            ),
            MessagesSampling::Reject,
        ),
        &[857, 872],
    ),
    tracked(
        with_effort(
            messages_row(
                "claude-opus-4-6",
                "Opus 4.6",
                8,
                true,
                RequestedThinking::AdaptiveDeprecatedBudget,
                DisabledThinking::WriteDisabled,
                ToolChoicePolicy::Keep,
            ),
            MessagesEffort::XHighToMax,
        ),
        &[858, 867],
    ),
    tracked(
        with_effort(
            messages_row(
                "claude-sonnet-4-6",
                "Sonnet 4.6",
                9,
                true,
                RequestedThinking::AdaptiveDeprecatedBudget,
                DisabledThinking::WriteDisabled,
                ToolChoicePolicy::Keep,
            ),
            MessagesEffort::XHighToMax,
        ),
        &[858, 867],
    ),
    probed(
        tracked(
            with_sampling(
                messages_row(
                    "claude-opus-5-5",
                    "Opus 5.5",
                    10,
                    true,
                    RequestedThinking::AdaptiveRejectManual,
                    DisabledThinking::Omit,
                    ToolChoicePolicy::ForceAuto,
                ),
                MessagesSampling::Keep,
            ),
            &[823, 865],
        ),
        &["CLAUDE-OPUS-5-5", "claude-opus-5-5@20260101"],
    ),
    probed(
        tracked(
            with_sampling(
                messages_row(
                    "claude-sonnet-5-5",
                    "Sonnet 5.5",
                    11,
                    true,
                    RequestedThinking::AdaptiveRejectManual,
                    DisabledThinking::BetweenTools,
                    ToolChoicePolicy::ForceAuto,
                ),
                MessagesSampling::Reject,
            ),
            &[823, 865],
        ),
        &["us.anthropic.claude-sonnet-5-5-v1:0"],
    ),
    tracked(
        with_sampling(
            messages_row(
                "claude-opus-5-6",
                "Opus 5.6",
                12,
                true,
                RequestedThinking::AdaptiveRejectManual,
                DisabledThinking::Omit,
                ToolChoicePolicy::ForceAuto,
            ),
            MessagesSampling::Reject,
        ),
        &[865],
    ),
    tracked(
        with_sampling(
            messages_row(
                "claude-sonnet-5-6",
                "Sonnet 5.6",
                13,
                true,
                RequestedThinking::AdaptiveRejectManual,
                DisabledThinking::Omit,
                ToolChoicePolicy::ForceAuto,
            ),
            MessagesSampling::Reject,
        ),
        &[865],
    ),
    probed(
        tracked(
            with_sampling(
                messages_row(
                    "claude-fable-5-1",
                    "Fable 5.1",
                    14,
                    false,
                    RequestedThinking::AdaptiveRejectManual,
                    DisabledThinking::Omit,
                    ToolChoicePolicy::ForceAuto,
                ),
                MessagesSampling::Reject,
            ),
            &[866],
        ),
        &["publishers/anthropic/models/claude-fable-5-1@20260101"],
    ),
    tracked(
        with_sampling(
            messages_row(
                "claude-fable-5-2",
                "Fable 5.2",
                15,
                false,
                RequestedThinking::AdaptiveRejectManual,
                DisabledThinking::Omit,
                ToolChoicePolicy::ForceAuto,
            ),
            MessagesSampling::Reject,
        ),
        &[866],
    ),
    tracked(
        with_sampling(
            messages_row(
                "claude-mythos-5-1",
                "Mythos 5.1",
                16,
                false,
                RequestedThinking::AdaptiveRejectManual,
                DisabledThinking::Omit,
                ToolChoicePolicy::ForceAuto,
            ),
            MessagesSampling::Reject,
        ),
        &[866],
    ),
    tracked(
        with_sampling(
            messages_row(
                "claude-mythos-5-2",
                "Mythos 5.2",
                17,
                false,
                RequestedThinking::AdaptiveRejectManual,
                DisabledThinking::Omit,
                ToolChoicePolicy::ForceAuto,
            ),
            MessagesSampling::Reject,
        ),
        &[866],
    ),
    openai_row(
        "o3",
        MatchKind::HyphenFamilyExcept { except: "o3-mini" },
        Some(ChatStop::Drop),
        None,
        None,
        &[823],
    ),
    openai_row(
        "o4-mini",
        MatchKind::HyphenFamily,
        Some(ChatStop::Drop),
        None,
        None,
        &[823],
    ),
    openai_row(
        "o1",
        MatchKind::HyphenFamily,
        None,
        None,
        Some(ChatMaxTokens::MaxCompletion),
        &[],
    ),
    openai_row(
        "o3",
        MatchKind::HyphenFamily,
        None,
        None,
        Some(ChatMaxTokens::MaxCompletion),
        &[],
    ),
    openai_row(
        "o4",
        MatchKind::HyphenFamily,
        None,
        None,
        Some(ChatMaxTokens::MaxCompletion),
        &[],
    ),
    openai_row(
        "gpt-5",
        MatchKind::RawPrefix { prefix: "gpt-5" },
        None,
        None,
        Some(ChatMaxTokens::MaxCompletion),
        &[],
    ),
    openai_row(
        "gpt-5",
        MatchKind::Exact,
        None,
        Some(Gpt5Sampling::Always),
        None,
        &[823],
    ),
    openai_row(
        "gpt-5-20",
        MatchKind::RawPrefix { prefix: "gpt-5-20" },
        None,
        Some(Gpt5Sampling::Always),
        None,
        &[],
    ),
    openai_row(
        "gpt-5-mini",
        MatchKind::HyphenFamily,
        None,
        Some(Gpt5Sampling::Always),
        None,
        &[],
    ),
    openai_row(
        "gpt-5-nano",
        MatchKind::HyphenFamily,
        None,
        Some(Gpt5Sampling::Always),
        None,
        &[],
    ),
    openai_row(
        "gpt-5.1",
        MatchKind::HyphenFamily,
        None,
        Some(Gpt5Sampling::UnlessEffortNone),
        None,
        &[823],
    ),
    openai_row(
        "gpt-5.2",
        MatchKind::HyphenFamily,
        None,
        Some(Gpt5Sampling::UnlessEffortNone),
        None,
        &[],
    ),
    openai_row(
        "gpt-5.4",
        MatchKind::HyphenFamily,
        None,
        Some(Gpt5Sampling::UnlessEffortNone),
        None,
        &[873],
    ),
    openai_row(
        "grok-4.7",
        MatchKind::HyphenFamily,
        Some(ChatStop::DropWithPenalties),
        None,
        None,
        &[875],
    ),
    openai_row(
        "grok-4.6",
        MatchKind::HyphenFamily,
        Some(ChatStop::DropWithPenalties),
        None,
        None,
        &[875],
    ),
    openai_row(
        "grok-4.5",
        MatchKind::HyphenFamily,
        Some(ChatStop::DropWithPenalties),
        None,
        None,
        &[875],
    ),
    openai_row(
        "grok-4.3",
        MatchKind::HyphenFamily,
        Some(ChatStop::DropWithPenalties),
        None,
        None,
        &[875],
    ),
    openai_row(
        "grok-4.20-multi-agent",
        MatchKind::HyphenFamily,
        Some(ChatStop::DropWithPenalties),
        None,
        None,
        &[875],
    ),
    gemini_budget_row(&[811, 823]),
    gemini_xhigh_row("gemini-3.5-flash", &[874]),
    gemini_xhigh_row("gemini-3.5-flash-lite", &[874]),
    gemini_xhigh_row("gemini-3.1-pro", &[874]),
    gemini_xhigh_row("gemini-3.1-flash-lite", &[874]),
    gemini_xhigh_row("gemini-3-flash", &[874]),
];

#[cfg(test)]
fn english_list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [first, second] => format!("{first} and {second}"),
        _ => {
            let (last, rest) = names.split_last().expect("at least one name");
            format!("{}, and {last}", rest.join(", "))
        }
    }
}

#[cfg(test)]
fn consume_doc_names(pred: impl Fn(&MatrixRow) -> bool) -> Vec<String> {
    let mut rows: Vec<&MatrixRow> = MATRIX
        .iter()
        .filter(|row| row.consume && pred(row))
        .collect();
    rows.sort_by_key(|row| row.doc_order);
    rows.iter().map(|row| row.doc_name.to_string()).collect()
}

#[cfg(test)]
fn between_tools_names() -> Vec<String> {
    consume_doc_names(|row| row.messages.disabled == Some(DisabledThinking::BetweenTools))
}

#[cfg(test)]
fn consume_max_reasoning_tokens_cell() -> String {
    let reject = english_list(&consume_doc_names(|row| {
        row.messages.requested == Some(RequestedThinking::AdaptiveRejectManual)
    }));
    let deprecated = english_list(&consume_doc_names(|row| {
        row.messages.requested == Some(RequestedThinking::AdaptiveDeprecatedBudget)
    }));
    let omit = english_list(&consume_doc_names(|row| {
        row.messages.disabled == Some(DisabledThinking::Omit)
    }));
    let between_names = between_tools_names();
    let between = english_list(&between_names);
    let between_verb = if between_names.len() == 1 {
        "writes"
    } else {
        "write"
    };
    let still_disabled = english_list(&consume_doc_names(|row| {
        row.messages.disabled == Some(DisabledThinking::WriteDisabled)
    }));
    format!(
        "`thinking.budget_tokens` for models that still take an enabled budget, including Haiku 4.5 (`claude-haiku-4-5` and `claude-haiku-4-5-20251001`). {reject} write `thinking.type` adaptive and omit `budget_tokens`. The loss detail is `{MODEL_REJECTS_ENABLED_THINKING}`. {deprecated} also write adaptive and omit `budget_tokens` because that budget is deprecated. The loss detail is `{MODEL_SHOULD_USE_ADAPTIVE_THINKING}`, not `{MODEL_REJECTS_ENABLED_THINKING}`. {omit} omit `thinking` when `include_thoughts` is false. The loss detail is `{MODEL_REJECTS_DISABLED_THINKING}`. {between} {between_verb} `thinking.type` between_tools when `include_thoughts` is false. {still_disabled} still write `thinking.type` disabled. That omit, between_tools, or disabled result holds only when `messages_thinking` is not a native `adaptive` or `between_tools` object. A suffix that starts with `-` is the same family, including a date. `claude-fable-5-1` and `claude-fable-5-2` are their own rows for sampling and follow Fable 5 for the thinking object. `claude-mythos-5-1` and `claude-mythos-5-2` are their own rows for sampling and follow Mythos 5 for the thinking object. A `-` immediately before the family is the same family (`sxs-claude-fable-5`). `claude-opus-4-70` is not Opus 4.7. `claude-opus-4-60` is not Opus 4.6. `claude-haiku-50` and `claude-haiku-5` are not Haiku 5.5. `claude-fable-50` and `myclaude-fable-5` are not Fable 5. `claude-opus-5-50` is not Opus 5.5 or Opus 5.6. `claude-sonnet-5-50` is not Sonnet 5.5 or Sonnet 5.6. `claude-fable-5-10` is not Fable 5.1."
    )
}

#[cfg(test)]
fn consume_include_thoughts_cell() -> String {
    let omit = english_list(&consume_doc_names(|row| {
        row.messages.disabled == Some(DisabledThinking::Omit)
    }));
    let between_names = between_tools_names();
    let between = english_list(&between_names);
    let between_verb = if between_names.len() == 1 {
        "writes"
    } else {
        "write"
    };
    format!(
        "`thinking.type` is `enabled`, `adaptive`, `between_tools`, or `disabled`. {omit} omit the object instead of writing `disabled` (`{MODEL_REJECTS_DISABLED_THINKING}`). {between} {between_verb} `thinking.type` between_tools instead of `disabled`. A caller `messages_thinking` object whose type is `adaptive` or `between_tools` is copied and is not rewritten, so those results do not apply, and `include_thoughts` is dropped (`native thinking object`). Fable 5.1, Fable 5.2, Mythos 5.1, and Mythos 5.2 follow Fable 5 and Mythos 5 for that object."
    )
}

#[cfg(test)]
fn consume_reasoning_effort_cell() -> String {
    let omit = english_list(&consume_doc_names(|row| {
        row.messages.disabled == Some(DisabledThinking::Omit)
    }));
    let between_names = between_tools_names();
    let between = english_list(&between_names);
    let (still_verb, because) = if between_names.len() == 1 {
        ("writes", "it writes")
    } else {
        ("write", "they write")
    };
    let xhigh = english_list(&consume_doc_names(|row| {
        row.messages.effort == Some(MessagesEffort::XHighToMax)
    }));
    format!(
        "`output_config.effort` when the trimmed string is non-empty. It is left unset when `include_thoughts` is false and the body writes `thinking.type` disabled, or when `include_thoughts` is false and a copied native object stays `adaptive` or `between_tools` on a model that would write `disabled`, dropping effort (`thinking disabled`), while models that omit `thinking` or write `between_tools` still write effort and do not rewrite that object. {omit} still write `output_config.effort` when `include_thoughts` is false, because they omit `thinking` instead. {between} still {still_verb} `output_config.effort` when `include_thoughts` is false, because {because} `between_tools` instead of `disabled`. When {xhigh} write the field, a trimmed effort that compares equal to `xhigh` in ASCII case-insensitive compare is written as `max`. The loss detail is `{MODEL_REJECTS_EFFORT_XHIGH}`. Any other effort, and any model whose effort column is blank, is written trimmed and unchanged, including `xhigh`."
    )
}

#[cfg(test)]
fn gemini_drop_xhigh_names() -> Vec<String> {
    let mut rows: Vec<&MatrixRow> = MATRIX
        .iter()
        .filter(|row| row.gemini_xhigh == Some(GeminiXHigh::Drop))
        .collect();
    rows.sort_by_key(|row| row.doc_order);
    rows.iter().map(|row| format!("`{}`", row.stem)).collect()
}

#[cfg(test)]
fn consume_gemini_max_reasoning_tokens_cell() -> String {
    format!(
        "`thinkingBudget` when `thinking_budget` is unset and no `thinkingLevel` is parsed. Gemini 2.x keeps that budget and drops the level. Generation 2 means the digits after `gemini-` are exactly `2`, including a `-` immediately before `gemini-`. On {}, a trimmed effort of `xhigh` or `x-high` is parsed as a level and then omitted. The paired budget is dropped before that omit. The budget detail is `thinking_budget and thinking_level are not supported together`. The level detail is `{MODEL_REJECTS_THINKING_LEVEL_XHIGH}`. The body has neither `thinkingBudget` nor `thinkingLevel`. Every other model drops the budget when a level is written. `gemini-3-pro` still writes `thinkingLevel` `xhigh`.",
        english_list(&gemini_drop_xhigh_names())
    )
}

#[cfg(test)]
fn consume_gemini_reasoning_effort_cell() -> String {
    format!(
        "`thinkingLevel` for `low`, `medium`, `high`, `minimal`, and `xhigh`. Gemini 2.x drops the level. {} omit `thinkingLevel` when the trimmed effort is `xhigh` or `x-high`. The loss detail is `{MODEL_REJECTS_THINKING_LEVEL_XHIGH}`. That omit does not rewrite `xhigh` to `high` and does not write `thinkingBudget`. A paired budget is dropped first, with detail `thinking_budget and thinking_level are not supported together`, so the body has neither field. Every other model drops `thinkingBudget` when the level is written. `gemini-3-pro` and `gemini-3.50` still write `thinkingLevel` `xhigh`. `gemini-3.50` is not `gemini-3.5-flash`. `gemini-3-flash-preview` matches `gemini-3-flash`. `gemini-3.1-pro-preview` matches `gemini-3.1-pro`. Any other nonempty effort is not written.",
        english_list(&gemini_drop_xhigh_names())
    )
}

#[cfg(test)]
fn label_or<'a, T>(value: Option<T>, label: fn(T) -> &'a str) -> &'a str {
    value.map(label).unwrap_or("")
}

#[cfg(test)]
fn render_model_matrix_markdown() -> String {
    let mut lines = vec![
        "A blank Messages sampling cell means keep. A blank Messages effort cell means write the trimmed effort unchanged. A blank Gemini xhigh cell means allow.".to_string(),
        String::new(),
        "| Stem | Norm | Match | Messages requested | Messages disabled | Messages tool | Messages sampling | Messages effort | Chat stop | GPT-5 sampling | Gemini thinking | Gemini xhigh | Chat max tokens | Status | Tracks |".to_string(),
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |".to_string(),
    ];
    for row in MATRIX {
        let tracks = row
            .tracks
            .iter()
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!(
            "| `{}` | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            row.stem,
            norm_label(row.norm),
            match_label(row.kind),
            label_or(row.messages.requested, requested_label),
            label_or(row.messages.disabled, disabled_label),
            label_or(row.messages.tool, tool_label),
            label_or(row.messages.sampling, messages_sampling_label),
            label_or(row.messages.effort, effort_label),
            label_or(row.chat_stop, stop_label),
            label_or(row.gpt5_sampling, sampling_label),
            label_or(row.gemini_thinking, gemini_label),
            label_or(row.gemini_xhigh, gemini_xhigh_label),
            label_or(row.chat_max_tokens, max_label),
            status_label(row.status),
            tracks,
        ));
    }
    lines.push(String::new());
    lines.push("## Negative ids".to_string());
    lines.push(String::new());
    for id in NON_MATCHES {
        lines.push(format!("- `{id}`"));
    }
    lines.push(String::new());
    lines.push("## Shorter-row ids".to_string());
    lines.push(String::new());
    lines.push("These ids match a shorter contract row. They are not default encode.".to_string());
    lines.push(String::new());
    for (id, parent) in SHORTER_ROW_IDS {
        lines.push(format!("- `{id}` stays on `{parent}`"));
    }
    lines.push(String::new());
    lines.push("## Not model gates".to_string());
    lines.push(String::new());
    for gate in NOT_MODEL_GATES {
        lines.push(format!("- {gate}"));
    }
    lines.join("\n")
}

#[cfg(test)]
fn norm_label(norm: IdNorm) -> &'static str {
    match norm {
        IdNorm::Messages => "messages",
        IdNorm::OpenAiLeaf => "openai leaf",
        IdNorm::GeminiLeaf => "gemini leaf",
    }
}

#[cfg(test)]
fn match_label(kind: MatchKind) -> String {
    match kind {
        MatchKind::HyphenFamily => "hyphen family".to_string(),
        MatchKind::Exact => "exact".to_string(),
        MatchKind::RawPrefix { prefix } => format!("prefix `{prefix}`"),
        MatchKind::HyphenFamilyExcept { except } => format!("hyphen family except `{except}`"),
        MatchKind::GeminiGeneration { digits } => format!("generation `{digits}`"),
    }
}

#[cfg(test)]
fn requested_label(value: RequestedThinking) -> &'static str {
    match value {
        RequestedThinking::EnabledBudget => "enabled budget",
        RequestedThinking::AdaptiveRejectManual => "adaptive, reject manual",
        RequestedThinking::AdaptiveDeprecatedBudget => "adaptive, deprecated budget",
    }
}

#[cfg(test)]
fn disabled_label(value: DisabledThinking) -> &'static str {
    match value {
        DisabledThinking::WriteDisabled => "write disabled",
        DisabledThinking::Omit => "omit",
        DisabledThinking::BetweenTools => "between_tools",
    }
}

#[cfg(test)]
fn messages_sampling_label(value: MessagesSampling) -> &'static str {
    match value {
        MessagesSampling::Keep => "keep",
        MessagesSampling::Reject => "reject",
    }
}

#[cfg(test)]
fn effort_label(value: MessagesEffort) -> &'static str {
    match value {
        MessagesEffort::XHighToMax => "xhigh to max",
        MessagesEffort::PassThrough => "",
    }
}

#[cfg(test)]
fn tool_label(value: ToolChoicePolicy) -> &'static str {
    match value {
        ToolChoicePolicy::Keep => "keep",
        ToolChoicePolicy::ForceAuto => "force auto",
    }
}

#[cfg(test)]
fn stop_label(value: ChatStop) -> &'static str {
    match value {
        ChatStop::Send => "send",
        ChatStop::Drop => "drop",
        ChatStop::DropWithPenalties => "drop with penalties",
    }
}

#[cfg(test)]
fn sampling_label(value: Gpt5Sampling) -> &'static str {
    match value {
        Gpt5Sampling::Allow => "allow",
        Gpt5Sampling::Always => "always",
        Gpt5Sampling::UnlessEffortNone => "unless effort none",
    }
}

#[cfg(test)]
fn gemini_label(value: GeminiThinking) -> &'static str {
    match value {
        GeminiThinking::BudgetNotLevel => "budget not level",
        GeminiThinking::LevelDropsBudget => "level drops budget",
    }
}

#[cfg(test)]
fn gemini_xhigh_label(value: GeminiXHigh) -> &'static str {
    match value {
        GeminiXHigh::Allow => "allow",
        GeminiXHigh::Drop => "drop xhigh",
    }
}

#[cfg(test)]
fn max_label(value: ChatMaxTokens) -> &'static str {
    match value {
        ChatMaxTokens::Classic => "classic",
        ChatMaxTokens::MaxCompletion => "max completion",
    }
}

#[cfg(test)]
fn status_label(status: RowStatus) -> &'static str {
    match status {
        RowStatus::Contract => "contract",
        RowStatus::Gap { .. } => "gap",
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ChatStop, DisabledThinking, Gpt5Sampling, IdNorm, MATRIX, MODEL_FORCES_TOOL_CHOICE_AUTO,
        MODEL_REJECTS_DISABLED_THINKING, MODEL_REJECTS_ENABLED_THINKING,
        MODEL_SHOULD_USE_ADAPTIVE_THINKING, MatchKind, MatrixRow, MessagesColumns, MessagesEffort,
        MessagesPolicy, MessagesSampling, NON_MATCHES, RequestedThinking, RowStatus,
        ToolChoicePolicy,
    };
    use crate::{
        IrItem, IrPart, IrRequest, IrSampling, IrToolChoice, LossAction, LossReport, Wire,
    };
    use serde_json::{Value, json};

    fn encode_on(wire: Wire, model: &str, sampling: IrSampling) -> (Value, LossReport) {
        let ir = IrRequest::new(
            model,
            vec![IrItem::User {
                parts: vec![IrPart::Text("hi".into())],
            }],
        )
        .with_sampling(sampling);
        let profile = crate::parse_profile_str(&format!(
            "schema_version = 1\nid = \"matrix\"\nwire = \"{}\"\n",
            wire.as_str()
        ))
        .expect("profile");
        let (bytes, report) = crate::encode(wire, &ir, &profile).expect("encode");
        (serde_json::from_slice(&bytes).expect("json"), report)
    }

    fn encode_messages(model: &str, sampling: IrSampling) -> (Value, LossReport) {
        encode_on(Wire::Messages, model, sampling)
    }

    fn messages_profile() -> crate::ResolvedProfile {
        crate::parse_profile_str("schema_version = 1\nid = \"matrix\"\nwire = \"messages\"\n")
            .expect("profile")
    }

    fn request_for(model: &str, sampling: IrSampling) -> IrRequest {
        IrRequest::new(
            model,
            vec![IrItem::User {
                parts: vec![IrPart::Text("hi".into())],
            }],
        )
        .with_sampling(sampling)
    }

    fn encode_raw(model: &str, sampling: IrSampling) -> (Vec<u8>, LossReport, IrRequest) {
        let ir = request_for(model, sampling);
        let (bytes, report) =
            crate::encode(Wire::Messages, &ir, &messages_profile()).expect("encode");
        (bytes, report, ir)
    }

    fn has_event(report: &LossReport, path: &str, action: LossAction, detail: &str) -> bool {
        report
            .events
            .iter()
            .any(|event| event.path == path && event.action == action && event.detail == detail)
    }

    fn assert_event(report: &LossReport, path: &str, action: LossAction, detail: &str) {
        assert!(
            has_event(report, path, action, detail),
            "missing {action:?} {path} {detail} in {report:?}"
        );
    }

    fn assert_no_detail(report: &LossReport, detail: &str) {
        assert!(
            report.events.iter().all(|event| event.detail != detail),
            "unexpected detail {detail} in {report:?}"
        );
    }

    fn tool_events(report: &LossReport) -> Vec<&crate::LossEvent> {
        report
            .events
            .iter()
            .filter(|event| event.path == "sampling.tool_choice")
            .collect()
    }

    fn near(body: &Value, key: &str, expect: f64) -> bool {
        body.get(key)
            .and_then(Value::as_f64)
            .is_some_and(|value| (value - expect).abs() < 1e-4)
    }

    fn messages_probes(row: &MatrixRow) -> Vec<String> {
        let stem = row.stem;
        let mut probes = vec![
            stem.to_string(),
            format!("sxs-{stem}"),
            format!("anthropic.{stem}"),
            format!("us.anthropic.{stem}"),
            format!("{stem}-20260101"),
            format!("xai/sxs-{stem}"),
        ];
        probes.extend(row.extra_probes.iter().map(|probe| (*probe).to_string()));
        probes
    }

    fn row_policy(row: &MatrixRow) -> MessagesPolicy {
        MessagesPolicy {
            requested: row.messages.requested.expect("requested"),
            disabled: row.messages.disabled.expect("disabled"),
            tool: row.messages.tool.expect("tool"),
            sampling: row.messages.sampling.unwrap_or(MessagesSampling::Keep),
            effort: row.messages.effort.unwrap_or(MessagesEffort::PassThrough),
        }
    }

    fn defaults() -> MessagesPolicy {
        MessagesPolicy {
            requested: RequestedThinking::EnabledBudget,
            disabled: DisabledThinking::WriteDisabled,
            tool: ToolChoicePolicy::Keep,
            sampling: MessagesSampling::Keep,
            effort: MessagesEffort::PassThrough,
        }
    }

    fn assert_fixture_r(model: &str, policy: MessagesPolicy) {
        let (body, report) = encode_messages(
            model,
            IrSampling::patch(|sampling| {
                sampling.include_thoughts = Some(true);
                sampling.thinking_budget = Some(2048);
                sampling.reasoning_effort = Some("high".into());
            }),
        );
        assert_event(
            &report,
            "sampling.include_thoughts",
            LossAction::Preserve,
            "messages thinking",
        );
        assert_event(
            &report,
            "sampling.reasoning_effort",
            LossAction::Preserve,
            "messages output_config.effort",
        );
        assert_eq!(
            body.pointer("/output_config/effort")
                .and_then(Value::as_str),
            Some("high"),
            "{model} {body}"
        );
        match policy.requested {
            RequestedThinking::AdaptiveRejectManual
            | RequestedThinking::AdaptiveDeprecatedBudget => {
                let detail = match policy.requested {
                    RequestedThinking::AdaptiveRejectManual => MODEL_REJECTS_ENABLED_THINKING,
                    _ => MODEL_SHOULD_USE_ADAPTIVE_THINKING,
                };
                let adaptive = json!({"type": "adaptive"});
                assert_eq!(body.get("thinking"), Some(&adaptive), "{model} {body}");
                assert!(body.pointer("/thinking/budget_tokens").is_none(), "{model}");
                assert_event(
                    &report,
                    "sampling.thinking_budget",
                    LossAction::Drop,
                    detail,
                );
                assert_eq!(
                    body.get("max_tokens").and_then(Value::as_u64),
                    Some(4096),
                    "{model} {body}"
                );
                assert_event(
                    &report,
                    "sampling.max_tokens",
                    LossAction::Degrade,
                    "messages requires max_tokens",
                );
                assert_no_detail(&report, "raised above thinking.budget_tokens");
            }
            RequestedThinking::EnabledBudget => {
                let enabled = json!({"type": "enabled", "budget_tokens": 2048});
                assert_eq!(body.get("thinking"), Some(&enabled), "{model} {body}");
                assert!(
                    report.events.iter().all(|event| {
                        !(event.path == "sampling.thinking_budget"
                            && event.action == LossAction::Drop)
                    }),
                    "{model} {report:?}"
                );
                assert_event(
                    &report,
                    "sampling.thinking_budget",
                    LossAction::Preserve,
                    "messages thinking.budget_tokens",
                );
                assert_eq!(
                    body.get("max_tokens").and_then(Value::as_u64),
                    Some(6144),
                    "{model} {body}"
                );
                assert_event(
                    &report,
                    "sampling.max_tokens",
                    LossAction::Degrade,
                    "raised above thinking.budget_tokens",
                );
            }
        }
    }

    fn assert_fixture_d(model: &str, policy: MessagesPolicy) {
        let (body, report) = encode_messages(
            model,
            IrSampling::patch(|sampling| {
                sampling.include_thoughts = Some(false);
                sampling.thinking_budget = Some(2048);
                sampling.max_reasoning_tokens = Some(2048);
                sampling.reasoning_effort = Some("high".into());
            }),
        );
        match policy.disabled {
            DisabledThinking::WriteDisabled => {
                let disabled = json!({"type": "disabled"});
                assert_eq!(body.get("thinking"), Some(&disabled), "{model} {body}");
                assert!(
                    body.pointer("/output_config/effort").is_none(),
                    "{model} {body}"
                );
                assert_event(
                    &report,
                    "sampling.include_thoughts",
                    LossAction::Preserve,
                    "messages thinking",
                );
                for path in [
                    "sampling.reasoning_effort",
                    "sampling.thinking_budget",
                    "sampling.max_reasoning_tokens",
                ] {
                    assert_event(&report, path, LossAction::Drop, "thinking disabled");
                }
                assert_no_detail(&report, MODEL_REJECTS_DISABLED_THINKING);
            }
            DisabledThinking::Omit => {
                assert!(body.get("thinking").is_none(), "{model} {body}");
                assert_eq!(
                    body.pointer("/output_config/effort")
                        .and_then(Value::as_str),
                    Some("high"),
                    "{model} {body}"
                );
                for path in [
                    "sampling.include_thoughts",
                    "sampling.thinking_budget",
                    "sampling.max_reasoning_tokens",
                ] {
                    assert_event(
                        &report,
                        path,
                        LossAction::Drop,
                        MODEL_REJECTS_DISABLED_THINKING,
                    );
                }
                assert_event(
                    &report,
                    "sampling.reasoning_effort",
                    LossAction::Preserve,
                    "messages output_config.effort",
                );
                assert_no_detail(&report, "thinking disabled");
            }
            DisabledThinking::BetweenTools => {
                let between = json!({"type": "between_tools"});
                assert_eq!(body.get("thinking"), Some(&between), "{model} {body}");
                assert!(
                    body.pointer("/thinking/budget_tokens").is_none(),
                    "{model} {body}"
                );
                assert_eq!(
                    body.pointer("/output_config/effort")
                        .and_then(Value::as_str),
                    Some("high"),
                    "{model} {body}"
                );
                assert_event(
                    &report,
                    "sampling.include_thoughts",
                    LossAction::Preserve,
                    "messages thinking",
                );
                for path in ["sampling.thinking_budget", "sampling.max_reasoning_tokens"] {
                    assert_event(
                        &report,
                        path,
                        LossAction::Drop,
                        super::BETWEEN_TOOLS_OMITS_BUDGET,
                    );
                }
                assert_event(
                    &report,
                    "sampling.reasoning_effort",
                    LossAction::Preserve,
                    "messages output_config.effort",
                );
                assert_no_detail(&report, "thinking disabled");
                assert_no_detail(&report, MODEL_REJECTS_DISABLED_THINKING);
            }
        }
    }

    fn assert_fixture_sampling(model: &str, policy: MessagesPolicy) {
        let (body, report) = encode_messages(
            model,
            IrSampling::patch(|sampling| {
                sampling.thinking_budget = Some(2048);
                sampling.reasoning_effort = Some("high".into());
                sampling.temperature = Some(0.2);
                sampling.top_p = Some(0.9);
                sampling.top_k = Some(5);
            }),
        );
        assert_eq!(
            body.pointer("/thinking/type").and_then(Value::as_str),
            Some("adaptive"),
            "{model} {body}"
        );
        match policy.sampling {
            MessagesSampling::Reject => {
                assert!(body.get("temperature").is_none(), "{model} {body}");
                assert!(body.get("top_p").is_none(), "{model} {body}");
                assert!(body.get("top_k").is_none(), "{model} {body}");
                assert_event(
                    &report,
                    "sampling.temperature",
                    LossAction::Drop,
                    super::MODEL_REJECTS_TEMPERATURE,
                );
                assert_event(
                    &report,
                    "sampling.top_p",
                    LossAction::Drop,
                    super::MODEL_REJECTS_TOP_P,
                );
                assert_event(
                    &report,
                    "sampling.top_k",
                    LossAction::Drop,
                    super::MODEL_REJECTS_TOP_K,
                );
                assert_no_detail(&report, "temperature and top_p cannot both be specified");
                assert_no_detail(&report, "thinking omits temperature");
                assert_no_detail(&report, "thinking omits top_p");
                assert_no_detail(&report, "thinking omits top_k");
            }
            MessagesSampling::Keep => {
                assert!(near(&body, "temperature", 0.2), "{model} {body}");
                assert_eq!(
                    body.get("top_k").and_then(Value::as_u64),
                    Some(5),
                    "{model} {body}"
                );
                assert!(body.get("top_p").is_none(), "{model} {body}");
                assert_event(
                    &report,
                    "sampling.top_p",
                    LossAction::Drop,
                    "temperature and top_p cannot both be specified",
                );
                assert_no_detail(&report, super::MODEL_REJECTS_TEMPERATURE);
                assert_no_detail(&report, "thinking omits temperature");
            }
        }
    }

    fn assert_fixture_xhigh(model: &str, policy: MessagesPolicy) {
        let (body, report) = encode_messages(
            model,
            IrSampling::patch(|sampling| {
                sampling.include_thoughts = Some(true);
                sampling.thinking_budget = Some(2048);
                sampling.reasoning_effort = Some("xhigh".into());
            }),
        );
        let adaptive = json!({"type": "adaptive"});
        assert_eq!(body.get("thinking"), Some(&adaptive), "{model} {body}");
        assert!(
            body.pointer("/thinking/budget_tokens").is_none(),
            "{model} {body}"
        );
        let budget_detail = match policy.requested {
            RequestedThinking::AdaptiveRejectManual => MODEL_REJECTS_ENABLED_THINKING,
            RequestedThinking::AdaptiveDeprecatedBudget => MODEL_SHOULD_USE_ADAPTIVE_THINKING,
            RequestedThinking::EnabledBudget => {
                panic!("{model} contract row is not an enabled budget")
            }
        };
        assert_event(
            &report,
            "sampling.thinking_budget",
            LossAction::Drop,
            budget_detail,
        );
        match policy.effort {
            MessagesEffort::XHighToMax => {
                assert_eq!(
                    body.pointer("/output_config/effort")
                        .and_then(Value::as_str),
                    Some("max"),
                    "{model} {body}"
                );
                assert_event(
                    &report,
                    "sampling.reasoning_effort",
                    LossAction::Degrade,
                    super::MODEL_REJECTS_EFFORT_XHIGH,
                );
                assert!(
                    report.events.iter().all(|event| {
                        !(event.path == "sampling.reasoning_effort"
                            && event.action == LossAction::Preserve)
                    }),
                    "{model} {report:?}"
                );
            }
            MessagesEffort::PassThrough => {
                assert_eq!(
                    body.pointer("/output_config/effort")
                        .and_then(Value::as_str),
                    Some("xhigh"),
                    "{model} {body}"
                );
                assert_no_detail(&report, super::MODEL_REJECTS_EFFORT_XHIGH);
                assert_event(
                    &report,
                    "sampling.reasoning_effort",
                    LossAction::Preserve,
                    "messages output_config.effort",
                );
            }
        }
    }

    fn assert_fixture_t(model: &str, policy: MessagesPolicy) {
        for (choice, kept_type, kept_name) in [
            (
                IrToolChoice::Named("get_weather".into()),
                "tool",
                Some("get_weather"),
            ),
            (IrToolChoice::Required, "any", None),
        ] {
            let (body, report) = encode_messages(
                model,
                IrSampling::patch(|sampling| {
                    sampling.max_tokens = Some(16);
                    sampling.tool_choice = choice;
                }),
            );
            let events = tool_events(&report);
            match policy.tool {
                ToolChoicePolicy::ForceAuto => {
                    assert_eq!(
                        body.pointer("/tool_choice/type").and_then(Value::as_str),
                        Some("auto"),
                        "{model} {body}"
                    );
                    assert!(body.pointer("/tool_choice/name").is_none(), "{model}");
                    assert_eq!(events.len(), 1, "{model} {report:?}");
                    assert_eq!(events[0].action, LossAction::Degrade);
                    assert_eq!(events[0].detail, MODEL_FORCES_TOOL_CHOICE_AUTO);
                }
                ToolChoicePolicy::Keep => {
                    assert_eq!(
                        body.pointer("/tool_choice/type").and_then(Value::as_str),
                        Some(kept_type),
                        "{model} {body}"
                    );
                    assert_eq!(
                        body.pointer("/tool_choice/name").and_then(Value::as_str),
                        kept_name,
                        "{model} {body}"
                    );
                    assert!(events.is_empty(), "{model} {report:?}");
                }
            }
        }
    }

    fn assert_fixture_e(model: &str) {
        let (body, report) = encode_messages(
            model,
            IrSampling::patch(|sampling| {
                sampling.reasoning_effort = Some("high".into());
            }),
        );
        assert!(body.get("thinking").is_none(), "{model} {body}");
        assert!(body.pointer("/thinking/budget_tokens").is_none(), "{model}");
        assert_eq!(
            body.pointer("/output_config/effort")
                .and_then(Value::as_str),
            Some("high"),
            "{model} {body}"
        );
        assert!(
            report
                .events
                .iter()
                .all(|event| event.path != "sampling.thinking_budget"),
            "{model} {report:?}"
        );
        assert_event(
            &report,
            "sampling.reasoning_effort",
            LossAction::Preserve,
            "messages output_config.effort",
        );
        if super::messages_policy(model).effort == MessagesEffort::XHighToMax {
            let (xhigh_body, xhigh_report) = encode_messages(
                model,
                IrSampling::patch(|sampling| {
                    sampling.reasoning_effort = Some("xhigh".into());
                }),
            );
            assert!(xhigh_body.get("thinking").is_none(), "{model} {xhigh_body}");
            assert_eq!(
                xhigh_body
                    .pointer("/output_config/effort")
                    .and_then(Value::as_str),
                Some("max"),
                "{model} {xhigh_body}"
            );
            assert_event(
                &xhigh_report,
                "sampling.reasoning_effort",
                LossAction::Degrade,
                super::MODEL_REJECTS_EFFORT_XHIGH,
            );
            assert_no_preserve_effort(&xhigh_report);
        }
    }

    #[test]
    fn gap_rows_name_a_nonzero_issue() {
        for row in MATRIX {
            if let RowStatus::Gap { issue } = row.status {
                assert_ne!(issue, 0, "{}", row.stem);
            }
        }
    }

    #[test]
    fn gap_row_does_not_change_messages_policy() {
        let gap = MatrixRow {
            stem: "claude-opus-4-5",
            doc_name: "Opus 4.5",
            doc_order: 0,
            consume: false,
            norm: IdNorm::Messages,
            kind: MatchKind::HyphenFamily,
            messages: MessagesColumns {
                requested: Some(RequestedThinking::AdaptiveRejectManual),
                disabled: Some(DisabledThinking::Omit),
                tool: Some(ToolChoicePolicy::ForceAuto),
                sampling: Some(MessagesSampling::Reject),
                effort: Some(MessagesEffort::XHighToMax),
            },
            chat_stop: None,
            gpt5_sampling: None,
            chat_max_tokens: None,
            gemini_thinking: None,
            gemini_xhigh: None,
            status: RowStatus::Gap { issue: 900 },
            tracks: &[],
            extra_probes: &[],
        };
        assert_eq!(
            super::messages_policy_from(&[gap], "claude-opus-4-5"),
            defaults()
        );
        let contract = MatrixRow {
            status: RowStatus::Contract,
            ..gap
        };
        assert_eq!(
            super::messages_policy_from(&[contract], "claude-opus-4-5"),
            MessagesPolicy {
                requested: RequestedThinking::AdaptiveRejectManual,
                disabled: DisabledThinking::Omit,
                tool: ToolChoicePolicy::ForceAuto,
                sampling: MessagesSampling::Reject,
                effort: MessagesEffort::XHighToMax,
            }
        );
    }

    #[test]
    fn shipped_rows_track_856_857_858() {
        for issue in [856, 857, 858, 865, 866, 867, 872, 873, 874, 875] {
            assert!(
                MATRIX.iter().any(|row| row.tracks.contains(&issue)),
                "{issue}"
            );
        }
    }

    #[test]
    fn messages_rows_set_all_three_columns() {
        for row in MATRIX {
            let messages_set = [
                row.messages.requested.is_some(),
                row.messages.disabled.is_some(),
                row.messages.tool.is_some(),
            ];
            let other = row.chat_stop.is_some()
                || row.gpt5_sampling.is_some()
                || row.chat_max_tokens.is_some()
                || row.gemini_thinking.is_some()
                || row.gemini_xhigh.is_some();
            if row.norm == IdNorm::Messages {
                assert!(messages_set.iter().all(|set| *set), "{}", row.stem);
                assert!(!other, "{}", row.stem);
            } else {
                assert!(messages_set.iter().all(|set| !*set), "{}", row.stem);
                assert!(row.messages.sampling.is_none(), "{}", row.stem);
                assert!(row.messages.effort.is_none(), "{}", row.stem);
            }
        }
    }

    #[test]
    fn no_duplicate_stems() {
        let mut seen = std::collections::HashSet::new();
        for row in MATRIX {
            let extra = match row.kind {
                MatchKind::RawPrefix { prefix } => prefix,
                MatchKind::HyphenFamilyExcept { except } => except,
                MatchKind::GeminiGeneration { digits } => digits,
                MatchKind::HyphenFamily | MatchKind::Exact => "",
            };
            let key = format!("{:?}:{:?}:{}:{extra}", row.norm, row.kind, row.stem);
            assert!(seen.insert(key.clone()), "duplicate {key}");
        }
    }

    #[test]
    fn resolve_opus_5_and_opus_5_5() {
        let opus5 = super::messages_policy("claude-opus-5");
        let opus55 = super::messages_policy("claude-opus-5-5");
        assert_eq!(opus5.requested, RequestedThinking::AdaptiveRejectManual);
        assert_eq!(opus5.disabled, DisabledThinking::WriteDisabled);
        assert_eq!(opus5.tool, ToolChoicePolicy::Keep);
        assert_eq!(opus55.requested, opus5.requested);
        assert_eq!(opus55.disabled, DisabledThinking::Omit);
        assert_eq!(opus55.tool, ToolChoicePolicy::ForceAuto);
        assert_eq!(opus5.sampling, MessagesSampling::Reject);
        assert_eq!(opus55.sampling, MessagesSampling::Keep);
        let sonnet5 = super::messages_policy("claude-sonnet-5");
        let sonnet55 = super::messages_policy("claude-sonnet-5-5");
        assert_eq!(sonnet5.sampling, MessagesSampling::Reject);
        assert_eq!(sonnet5.tool, ToolChoicePolicy::Keep);
        assert_eq!(sonnet55.tool, ToolChoicePolicy::ForceAuto);
        assert_eq!(sonnet55.requested, RequestedThinking::AdaptiveRejectManual);
        assert_eq!(sonnet55.disabled, DisabledThinking::BetweenTools);
        assert_eq!(sonnet55.sampling, MessagesSampling::Reject);
        for model in ["claude-opus-5-6", "claude-sonnet-5-6"] {
            let policy = super::messages_policy(model);
            assert_eq!(policy.disabled, DisabledThinking::Omit, "{model}");
            assert_eq!(policy.tool, ToolChoicePolicy::ForceAuto, "{model}");
            assert_eq!(policy.sampling, MessagesSampling::Reject, "{model}");
            assert_eq!(policy.effort, MessagesEffort::PassThrough, "{model}");
        }
        assert_eq!(
            super::messages_policy("claude-opus-4-6").effort,
            MessagesEffort::XHighToMax
        );
        assert_eq!(
            super::messages_policy("claude-opus-4-7").effort,
            MessagesEffort::PassThrough
        );
        assert_eq!(super::messages_policy("claude-fable-50"), defaults());
        assert_eq!(super::messages_policy("claude-haiku-5"), defaults());
    }

    #[test]
    fn shorter_row_ids_stay_on_the_parent() {
        for (id, parent) in super::SHORTER_ROW_IDS {
            assert_eq!(
                super::messages_policy(id),
                super::messages_policy(parent),
                "{id}"
            );
        }
    }

    #[test]
    fn sampling_and_effort_columns() {
        let column = |stem: &str| {
            let row = MATRIX
                .iter()
                .find(|row| row.stem == stem && row.norm == IdNorm::Messages)
                .unwrap_or_else(|| panic!("missing {stem}"));
            (row.messages.sampling, row.messages.effort)
        };
        assert_eq!(column("claude-fable-5").0, Some(MessagesSampling::Keep));
        assert_eq!(column("claude-mythos-5").0, Some(MessagesSampling::Keep));
        for stem in [
            "claude-haiku-5-5",
            "claude-opus-4-7",
            "claude-opus-4-8",
            "claude-opus-5",
            "claude-sonnet-5",
            "claude-fable-5-1",
            "claude-fable-5-2",
            "claude-mythos-5-1",
            "claude-mythos-5-2",
            "claude-sonnet-5-5",
            "claude-opus-5-6",
            "claude-sonnet-5-6",
        ] {
            assert_eq!(column(stem).0, Some(MessagesSampling::Reject), "{stem}");
        }
        assert_eq!(column("claude-opus-5-5").0, Some(MessagesSampling::Keep));
        assert_eq!(column("claude-opus-4-6").0, None);
        assert_eq!(column("claude-sonnet-4-6").0, None);
        assert_eq!(
            column("claude-opus-4-6").1,
            Some(MessagesEffort::XHighToMax)
        );
        assert_eq!(
            column("claude-sonnet-4-6").1,
            Some(MessagesEffort::XHighToMax)
        );
        let xhigh: Vec<_> = MATRIX
            .iter()
            .filter(|row| row.messages.effort == Some(MessagesEffort::XHighToMax))
            .map(|row| row.stem)
            .collect();
        assert_eq!(xhigh, ["claude-opus-4-6", "claude-sonnet-4-6"]);
        assert!(
            MATRIX
                .iter()
                .all(|row| row.messages.effort != Some(MessagesEffort::PassThrough))
        );
        assert_eq!(column("claude-opus-4-7").1, None);
    }

    #[test]
    fn messages_contract_encode_matches_rows() {
        for row in MATRIX
            .iter()
            .filter(|row| row.norm == IdNorm::Messages && matches!(row.status, RowStatus::Contract))
        {
            let expected = row_policy(row);
            for probe in messages_probes(row) {
                assert_eq!(super::messages_policy(&probe), expected, "{probe}");
                assert_fixture_r(&probe, expected);
                assert_fixture_d(&probe, expected);
                assert_fixture_t(&probe, expected);
                assert_fixture_e(&probe);
                assert_fixture_sampling(&probe, expected);
                assert_fixture_xhigh(&probe, expected);
            }
        }
        let (body, report) = encode_messages(
            "claude-opus-4-6",
            IrSampling::patch(|sampling| {
                sampling.max_reasoning_tokens = Some(2048);
                sampling.reasoning_effort = Some("high".into());
            }),
        );
        assert_eq!(
            body.pointer("/thinking/type").and_then(Value::as_str),
            Some("adaptive")
        );
        assert_event(
            &report,
            "sampling.max_reasoning_tokens",
            LossAction::Drop,
            MODEL_SHOULD_USE_ADAPTIVE_THINKING,
        );
        assert!(
            report
                .events
                .iter()
                .all(|event| event.path != "sampling.thinking_budget"),
            "{report:?}"
        );
        let (body, report) = encode_messages(
            "claude-haiku-5-5",
            IrSampling::patch(|sampling| {
                sampling.max_reasoning_tokens = Some(2048);
                sampling.reasoning_effort = Some("high".into());
            }),
        );
        assert_eq!(
            body.pointer("/thinking/type").and_then(Value::as_str),
            Some("adaptive"),
            "{body}"
        );
        assert_event(
            &report,
            "sampling.max_reasoning_tokens",
            LossAction::Drop,
            MODEL_REJECTS_ENABLED_THINKING,
        );
    }

    #[test]
    fn messages_r0_default_budget_only_on_enabled_models() {
        for model in ["claude-opus-4-6", "claude-opus-4-7"] {
            let (body, report) = encode_messages(
                model,
                IrSampling::patch(|sampling| {
                    sampling.include_thoughts = Some(true);
                }),
            );
            let adaptive = json!({"type": "adaptive"});
            assert_eq!(body.get("thinking"), Some(&adaptive), "{model} {body}");
            assert!(
                report
                    .events
                    .iter()
                    .all(|event| event.path != "sampling.thinking_budget"),
                "{model} {report:?}"
            );
            assert_eq!(body.get("max_tokens").and_then(Value::as_u64), Some(4096));
            assert_ne!(body.pointer("/thinking/budget_tokens"), Some(&json!(10240)));
        }
        let (body, report) = encode_messages(
            "claude-opus-4-5",
            IrSampling::patch(|sampling| {
                sampling.include_thoughts = Some(true);
            }),
        );
        let enabled = json!({"type": "enabled", "budget_tokens": 10240});
        assert_eq!(body.get("thinking"), Some(&enabled), "{body}");
        assert_eq!(body.get("max_tokens").and_then(Value::as_u64), Some(14336));
        assert_event(
            &report,
            "sampling.max_tokens",
            LossAction::Degrade,
            "raised above thinking.budget_tokens",
        );
    }

    #[test]
    fn messages_negative_ids_use_the_default() {
        for model in NON_MATCHES {
            let policy = super::messages_policy(model);
            assert_eq!(policy, defaults(), "{model}");
            assert_fixture_r(model, policy);
            assert_fixture_d(model, policy);
            assert_fixture_t(model, policy);
        }
    }

    #[test]
    fn messages_fable_parallel_flag_and_native_tool() {
        for model in ["claude-fable-5", "claude-mythos-5-2"] {
            let (body, report) = encode_messages(
                model,
                IrSampling::patch(|sampling| {
                    sampling.tool_choice = IrToolChoice::Named("get_weather".into());
                    sampling.parallel_tool_calls = Some(false);
                }),
            );
            assert_eq!(
                body.pointer("/tool_choice/type").and_then(Value::as_str),
                Some("auto"),
                "{model} {body}"
            );
            assert_eq!(
                body.pointer("/tool_choice/disable_parallel_tool_use"),
                Some(&json!(true)),
                "{model} {body}"
            );
            assert!(body.pointer("/tool_choice/name").is_none(), "{model}");
            assert_eq!(tool_events(&report).len(), 1, "{model} {report:?}");
        }
        let (body, report) = encode_messages(
            "claude-fable-5",
            IrSampling::patch(|sampling| {
                sampling.tool_choice = IrToolChoice::Auto;
            }),
        );
        assert!(body.get("tool_choice").is_none(), "{body}");
        assert!(tool_events(&report).is_empty(), "{report:?}");
        let (body, report) = encode_messages(
            "claude-fable-5",
            IrSampling::patch(|sampling| {
                sampling.tool_choice = IrToolChoice::None;
            }),
        );
        let none = json!({"type": "none"});
        assert_eq!(body.get("tool_choice"), Some(&none), "{body}");
        assert!(tool_events(&report).is_empty(), "{report:?}");
        let (body, report) = encode_messages(
            "claude-fable-5",
            IrSampling::patch(|sampling| {
                sampling.messages_thinking = Some(json!({"type": "adaptive"}));
                sampling.tool_choice = IrToolChoice::Named("get_weather".into());
            }),
        );
        assert_eq!(
            body.pointer("/thinking/type").and_then(Value::as_str),
            Some("adaptive"),
            "{body}"
        );
        let events = tool_events(&report);
        assert_eq!(events.len(), 1, "{report:?}");
        assert_eq!(events[0].detail, MODEL_FORCES_TOOL_CHOICE_AUTO);
        assert_no_detail(&report, "thinking forces tool_choice auto");
    }

    fn sampling_with_temperature(model: &str, sampling: IrSampling) -> (Value, LossReport) {
        encode_messages(model, sampling)
    }

    #[test]
    fn messages_thinking_type_gates_temperature_and_tool_loss() {
        for model in [
            "claude-opus-4-6",
            "claude-sonnet-4-6",
            "claude-fable-5",
            "claude-mythos-5",
        ] {
            let (body, report) = sampling_with_temperature(
                model,
                IrSampling::patch(|sampling| {
                    sampling.thinking_budget = Some(2048);
                    sampling.reasoning_effort = Some("high".into());
                    sampling.temperature = Some(0.2);
                    sampling.top_k = Some(5);
                }),
            );
            assert_eq!(
                body.pointer("/thinking/type").and_then(Value::as_str),
                Some("adaptive"),
                "{model} {body}"
            );
            assert!(near(&body, "temperature", 0.2), "{model} {body}");
            assert_eq!(
                body.get("top_k").and_then(Value::as_u64),
                Some(5),
                "{model}"
            );
            assert_no_detail(&report, "thinking omits temperature");
            assert_no_detail(&report, "thinking omits top_k");
            assert_no_detail(&report, "thinking omits top_p");
        }
        for (model, thinking) in [("claude-fable-5", None), ("claude-mythos-5", None)] {
            let (body, report) = sampling_with_temperature(
                model,
                IrSampling::patch(|sampling| {
                    sampling.include_thoughts = Some(false);
                    sampling.temperature = Some(0.2);
                    sampling.top_k = Some(5);
                }),
            );
            assert_eq!(
                body.pointer("/thinking/type").and_then(Value::as_str),
                thinking,
                "{model} {body}"
            );
            assert!(near(&body, "temperature", 0.2), "{model} {body}");
            assert_eq!(body.get("top_k").and_then(Value::as_u64), Some(5));
            assert_no_detail(&report, "thinking omits temperature");
            assert_no_detail(&report, "thinking omits top_k");
        }
        let (body, report) = sampling_with_temperature(
            "claude-opus-4-7",
            IrSampling::patch(|sampling| {
                sampling.include_thoughts = Some(false);
                sampling.temperature = Some(0.2);
                sampling.top_k = Some(5);
            }),
        );
        assert_eq!(
            body.pointer("/thinking/type").and_then(Value::as_str),
            Some("disabled"),
            "{body}"
        );
        assert!(body.get("temperature").is_none(), "{body}");
        assert!(body.get("top_k").is_none(), "{body}");
        assert_event(
            &report,
            "sampling.temperature",
            LossAction::Drop,
            super::MODEL_REJECTS_TEMPERATURE,
        );
        assert_no_detail(&report, "thinking omits temperature");
        assert_no_detail(&report, "thinking omits top_k");
        for model in ["claude-opus-4-6", "claude-fable-5"] {
            let (body, report) = sampling_with_temperature(
                model,
                IrSampling::patch(|sampling| {
                    sampling.thinking_budget = Some(2048);
                    sampling.temperature = Some(0.2);
                    sampling.top_p = Some(0.9);
                }),
            );
            assert!(near(&body, "temperature", 0.2), "{model} {body}");
            assert!(body.get("top_p").is_none(), "{model} {body}");
            assert_event(
                &report,
                "sampling.top_p",
                LossAction::Drop,
                "temperature and top_p cannot both be specified",
            );
            assert_no_detail(&report, "thinking omits top_p");
            assert_no_detail(&report, "thinking omits temperature");
        }
        for model in ["claude-opus-4-5", "claude-haiku-4-5"] {
            let (body, report) = sampling_with_temperature(
                model,
                IrSampling::patch(|sampling| {
                    sampling.thinking_budget = Some(2048);
                    sampling.temperature = Some(0.2);
                    sampling.top_p = Some(0.9);
                    sampling.top_k = Some(5);
                    sampling.tool_choice = IrToolChoice::Named("get_weather".into());
                }),
            );
            let enabled = json!({"type": "enabled", "budget_tokens": 2048});
            assert_eq!(body.get("thinking"), Some(&enabled), "{model} {body}");
            assert!(body.get("temperature").is_none(), "{model}");
            assert!(body.get("top_p").is_none(), "{model}");
            assert!(body.get("top_k").is_none(), "{model}");
            assert_event(
                &report,
                "sampling.temperature",
                LossAction::Drop,
                "thinking omits temperature",
            );
            assert_event(
                &report,
                "sampling.top_p",
                LossAction::Drop,
                "thinking omits top_p",
            );
            assert_event(
                &report,
                "sampling.top_k",
                LossAction::Drop,
                "thinking omits top_k",
            );
            assert_no_detail(&report, "temperature and top_p cannot both be specified");
            let auto = json!({"type": "auto"});
            assert_eq!(body.get("tool_choice"), Some(&auto), "{model} {body}");
            let events = tool_events(&report);
            assert_eq!(events.len(), 1, "{model} {report:?}");
            assert_eq!(events[0].action, LossAction::Degrade);
            assert_eq!(events[0].detail, "thinking forces tool_choice auto");
            assert_no_detail(&report, MODEL_FORCES_TOOL_CHOICE_AUTO);
        }
        for model in ["claude-fable-5", "claude-mythos-5"] {
            let (body, report) = sampling_with_temperature(
                model,
                IrSampling::patch(|sampling| {
                    sampling.thinking_budget = Some(2048);
                    sampling.temperature = Some(0.2);
                    sampling.top_p = Some(0.9);
                    sampling.tool_choice = IrToolChoice::Named("get_weather".into());
                }),
            );
            assert_eq!(
                body.pointer("/thinking/type").and_then(Value::as_str),
                Some("adaptive"),
                "{model}"
            );
            assert!(near(&body, "temperature", 0.2), "{model} {body}");
            assert_event(
                &report,
                "sampling.top_p",
                LossAction::Drop,
                "temperature and top_p cannot both be specified",
            );
            let auto = json!({"type": "auto"});
            assert_eq!(body.get("tool_choice"), Some(&auto), "{model} {body}");
            let events = tool_events(&report);
            assert_eq!(events.len(), 1, "{model} {report:?}");
            assert_eq!(events[0].detail, MODEL_FORCES_TOOL_CHOICE_AUTO);
            assert_no_detail(&report, "thinking forces tool_choice auto");
            assert_no_detail(&report, "thinking omits temperature");
        }
        for model in [
            "claude-opus-4-7",
            "claude-opus-4-6",
            "claude-sonnet-4-6",
            "claude-haiku-5-5",
        ] {
            let (body, report) = sampling_with_temperature(
                model,
                IrSampling::patch(|sampling| {
                    sampling.thinking_budget = Some(2048);
                    sampling.tool_choice = IrToolChoice::Named("get_weather".into());
                }),
            );
            assert_eq!(
                body.pointer("/thinking/type").and_then(Value::as_str),
                Some("adaptive"),
                "{model}"
            );
            assert_eq!(
                body.pointer("/tool_choice/type").and_then(Value::as_str),
                Some("tool"),
                "{model} {body}"
            );
            assert_eq!(
                body.pointer("/tool_choice/name").and_then(Value::as_str),
                Some("get_weather"),
                "{model}"
            );
            assert!(tool_events(&report).is_empty(), "{model} {report:?}");
        }
    }

    fn assert_stop(model: &str, dropped: bool) {
        let (body, report) = encode_on(
            Wire::ChatCompletions,
            model,
            IrSampling::patch(|sampling| {
                sampling.stop = vec!["END".into()];
            }),
        );
        if dropped {
            assert!(body.get("stop").is_none(), "{model} {body}");
            assert_event(
                &report,
                "sampling.stop",
                LossAction::Drop,
                "o3 and o4-mini Chat Completions reject stop",
            );
        } else {
            assert_eq!(body.get("stop"), Some(&json!(["END"])), "{model} {body}");
            assert!(
                report
                    .events
                    .iter()
                    .all(|event| event.path != "sampling.stop" || event.action != LossAction::Drop),
                "{model} {report:?}"
            );
        }
    }

    #[test]
    fn chat_stop_contract_and_o3_mini_keeps_stop() {
        for model in [
            "o3",
            "sxs-o3",
            "openai/o3-2025-04-16",
            "o4-mini",
            "sxs-o4-mini",
        ] {
            assert_stop(model, true);
        }
        for model in ["o3-mini", "sxs-o3-mini", "gpt-4o", "o1"] {
            assert_stop(model, false);
        }
    }

    fn chat_logprobs(model: &str, effort: Option<&str>) -> (Value, LossReport) {
        encode_on(
            Wire::ChatCompletions,
            model,
            IrSampling::patch(|sampling| {
                sampling.logprobs = Some(true);
                sampling.top_logprobs = Some(2);
                if let Some(effort) = effort {
                    sampling.reasoning_effort = Some(effort.into());
                }
            }),
        )
    }

    fn responses_sampling(model: &str, effort: Option<&str>) -> (Value, LossReport) {
        encode_on(
            Wire::Responses,
            model,
            IrSampling::patch(|sampling| {
                sampling.temperature = Some(0.2);
                sampling.top_p = Some(0.9);
                if let Some(effort) = effort {
                    sampling.reasoning_effort = Some(effort.into());
                }
            }),
        )
    }

    fn assert_chat_logprobs_omitted(model: &str, effort: Option<&str>, detail: &'static str) {
        let (body, report) = chat_logprobs(model, effort);
        assert!(body.get("logprobs").is_none(), "{model} {body}");
        assert!(body.get("top_logprobs").is_none(), "{model} {body}");
        assert_event(&report, "sampling.logprobs", LossAction::Drop, detail);
        assert_event(&report, "sampling.top_logprobs", LossAction::Drop, detail);
        if detail == super::MODEL_REJECTS_LOGPROBS {
            assert_no_detail(&report, super::MODEL_REJECTS_LOGPROBS_UNLESS_EFFORT_NONE);
        }
    }

    fn assert_chat_logprobs_kept(model: &str, effort: Option<&str>) {
        let (body, report) = chat_logprobs(model, effort);
        assert_eq!(
            body.get("logprobs").and_then(Value::as_bool),
            Some(true),
            "{model}"
        );
        assert_eq!(
            body.get("top_logprobs").and_then(Value::as_u64),
            Some(2),
            "{model}"
        );
        assert!(
            report
                .events
                .iter()
                .all(|event| event.path != "sampling.logprobs" || event.action != LossAction::Drop),
            "{model} {report:?}"
        );
    }

    #[test]
    fn gpt5_sampling_contract_includes_effort_none() {
        for model in ["gpt-5", "sxs-gpt-5"] {
            assert_chat_logprobs_omitted(model, None, super::MODEL_REJECTS_LOGPROBS);
            assert_chat_logprobs_omitted(model, Some("none"), super::MODEL_REJECTS_LOGPROBS);
            let (body, report) = responses_sampling(model, Some("none"));
            assert!(body.get("temperature").is_none(), "{model} {body}");
            assert!(body.get("top_p").is_none(), "{model} {body}");
            assert_event(
                &report,
                "sampling.temperature",
                LossAction::Drop,
                super::MODEL_REJECTS_TEMPERATURE,
            );
            assert_event(
                &report,
                "sampling.top_p",
                LossAction::Drop,
                super::MODEL_REJECTS_TOP_P,
            );
            assert_no_detail(&report, super::MODEL_REJECTS_TEMPERATURE_UNLESS_EFFORT_NONE);
            assert_no_detail(&report, super::MODEL_REJECTS_TOP_P_UNLESS_EFFORT_NONE);
            let (logs, logs_report) = encode_on(
                Wire::Responses,
                model,
                IrSampling::patch(|sampling| {
                    sampling.reasoning_effort = Some("none".into());
                    sampling.top_logprobs = Some(2);
                }),
            );
            assert!(logs.get("top_logprobs").is_none(), "{model} {logs}");
            assert_event(
                &logs_report,
                "sampling.top_logprobs",
                LossAction::Drop,
                super::MODEL_REJECTS_TOP_LOGPROBS,
            );
            assert_no_detail(
                &logs_report,
                super::MODEL_REJECTS_TOP_LOGPROBS_UNLESS_EFFORT_NONE,
            );
            assert_no_detail(
                &logs_report,
                super::MODEL_REJECTS_LOGPROBS_UNLESS_EFFORT_NONE,
            );
        }
        for model in ["gpt-5.1", "sxs-gpt-5.1"] {
            assert_chat_logprobs_omitted(
                model,
                Some("low"),
                super::MODEL_REJECTS_LOGPROBS_UNLESS_EFFORT_NONE,
            );
            assert_chat_logprobs_kept(model, Some("none"));
            assert_chat_logprobs_kept(model, None);
            let (low_body, low_report) = responses_sampling(model, Some("low"));
            assert!(low_body.get("temperature").is_none(), "{model} {low_body}");
            assert!(low_body.get("top_p").is_none(), "{model}");
            assert_event(
                &low_report,
                "sampling.temperature",
                LossAction::Drop,
                super::MODEL_REJECTS_TEMPERATURE_UNLESS_EFFORT_NONE,
            );
            assert_event(
                &low_report,
                "sampling.top_p",
                LossAction::Drop,
                super::MODEL_REJECTS_TOP_P_UNLESS_EFFORT_NONE,
            );
            assert_no_detail(&low_report, super::MODEL_REJECTS_TEMPERATURE);
            for effort in [Some("none"), None] {
                let (body, report) = responses_sampling(model, effort);
                assert!(near(&body, "temperature", 0.2), "{model} {effort:?} {body}");
                assert!(near(&body, "top_p", 0.9), "{model} {body}");
                assert!(
                    report.events.iter().all(|event| {
                        event.path != "sampling.temperature" || event.action != LossAction::Drop
                    }),
                    "{model} {report:?}"
                );
            }
        }
        assert_chat_logprobs_kept("gpt-5.2", Some("none"));
        assert_chat_logprobs_omitted(
            "gpt-5.2",
            Some("low"),
            super::MODEL_REJECTS_LOGPROBS_UNLESS_EFFORT_NONE,
        );
    }

    #[test]
    fn gpt5_1_effort_none_still_drops_chat_temperature() {
        for model in ["gpt-5.1", "sxs-gpt-5.1"] {
            for effort in [Some("none"), None] {
                let (body, report) = encode_on(
                    Wire::ChatCompletions,
                    model,
                    IrSampling::patch(|sampling| {
                        sampling.max_tokens = Some(64);
                        sampling.temperature = Some(0.2);
                        sampling.logprobs = Some(true);
                        sampling.top_logprobs = Some(2);
                        if let Some(effort) = effort {
                            sampling.reasoning_effort = Some(effort.into());
                        }
                    }),
                );
                assert!(
                    body.get("temperature").is_none(),
                    "{model} {effort:?} {body}"
                );
                assert_eq!(
                    body.get("max_completion_tokens").and_then(Value::as_u64),
                    Some(64),
                    "{model} {body}"
                );
                assert_eq!(body.get("logprobs").and_then(Value::as_bool), Some(true));
                assert!(
                    report.events.iter().all(|event| {
                        event.path != "sampling.logprobs" || event.action != LossAction::Drop
                    }),
                    "{model} {report:?}"
                );
                let (responses, responses_report) = encode_on(
                    Wire::Responses,
                    model,
                    IrSampling::patch(|sampling| {
                        sampling.temperature = Some(0.2);
                        if let Some(effort) = effort {
                            sampling.reasoning_effort = Some(effort.into());
                        }
                    }),
                );
                assert!(
                    near(&responses, "temperature", 0.2),
                    "{model} {effort:?} {responses}"
                );
                assert!(
                    responses_report.events.iter().all(|event| {
                        event.path != "sampling.temperature" || event.action != LossAction::Drop
                    }),
                    "{model} {responses_report:?}"
                );
            }
        }
    }

    fn thinking_config(body: &Value) -> &Value {
        body.pointer("/generationConfig/thinkingConfig")
            .unwrap_or(&Value::Null)
    }

    #[test]
    fn gemini_generation_contract() {
        let both = IrSampling::patch(|sampling| {
            sampling.thinking_budget = Some(2048);
            sampling.reasoning_effort = Some("high".into());
        });
        for model in [
            "gemini-2",
            "gemini-2.5-flash",
            "gemini-2.0-flash",
            "sxs-gemini-2.5-flash",
            "foo-gemini-2",
            "models/gemini-2.5-flash-lite",
            "sxs-gemini-2.5-flash:tuned",
        ] {
            let (body, report) = encode_on(Wire::Gemini, model, both.clone());
            let config = thinking_config(&body);
            assert_eq!(
                config.get("thinkingBudget"),
                Some(&json!(2048)),
                "{model} {body}"
            );
            assert!(config.get("thinkingLevel").is_none(), "{model} {body}");
            assert_event(
                &report,
                "sampling.reasoning_effort",
                LossAction::Drop,
                "model accepts thinkingBudget, not thinkingLevel",
            );
        }
        for model in [
            "gemini-3-pro",
            "sxs-gemini-3-pro",
            "gemini-20-flash",
            "mygemini-2.5-flash",
        ] {
            let (body, report) = encode_on(Wire::Gemini, model, both.clone());
            let config = thinking_config(&body);
            assert_eq!(
                config.get("thinkingLevel").and_then(Value::as_str),
                Some("high"),
                "{model} {body}"
            );
            assert!(config.get("thinkingBudget").is_none(), "{model} {body}");
            assert_event(
                &report,
                "sampling.thinking_budget",
                LossAction::Drop,
                "thinking_budget and thinking_level are not supported together",
            );
        }
    }

    fn assert_completion(model: &str, max_completion: bool) {
        let (body, _) = encode_on(
            Wire::ChatCompletions,
            model,
            IrSampling::patch(|sampling| {
                sampling.max_tokens = Some(32);
            }),
        );
        if max_completion {
            assert_eq!(
                body.get("max_completion_tokens").and_then(Value::as_u64),
                Some(32),
                "{model} {body}"
            );
            assert!(body.get("max_tokens").is_none(), "{model}");
        } else {
            assert_eq!(
                body.get("max_tokens").and_then(Value::as_u64),
                Some(32),
                "{model}"
            );
            assert!(body.get("max_completion_tokens").is_none(), "{model}");
        }
    }

    #[test]
    fn chat_max_completion_contract() {
        for model in [
            "o1",
            "o3-mini",
            "o3",
            "gpt-5",
            "gpt-5.1",
            "gpt-50",
            "sxs-gpt-5",
        ] {
            assert_completion(model, true);
        }
        for model in ["o10", "o30"] {
            assert_completion(model, false);
        }
    }

    #[test]
    fn match_kind_quirks() {
        assert_eq!(
            super::gpt5_sampling_from_rows(MATRIX, "gpt-5-2000"),
            Gpt5Sampling::Always
        );
        assert_eq!(
            super::chat_max_tokens_from_rows(MATRIX, "gpt-5-2000"),
            super::ChatMaxTokens::MaxCompletion
        );
        let (body, _) = encode_on(
            Wire::ChatCompletions,
            "gpt-5-2000",
            IrSampling::patch(|sampling| {
                sampling.max_tokens = Some(32);
                sampling.logprobs = Some(true);
                sampling.reasoning_effort = Some("none".into());
            }),
        );
        assert!(body.get("logprobs").is_none(), "{body}");
        assert_eq!(
            body.get("max_completion_tokens").and_then(Value::as_u64),
            Some(32)
        );

        assert_eq!(
            super::gpt5_sampling_from_rows(MATRIX, "gpt-5-2"),
            Gpt5Sampling::Allow
        );
        let (body, _) = encode_on(
            Wire::ChatCompletions,
            "gpt-5-2",
            IrSampling::patch(|sampling| {
                sampling.max_tokens = Some(32);
                sampling.logprobs = Some(true);
                sampling.reasoning_effort = Some("low".into());
            }),
        );
        assert_eq!(
            body.get("logprobs").and_then(Value::as_bool),
            Some(true),
            "{body}"
        );
        assert_eq!(
            body.get("max_completion_tokens").and_then(Value::as_u64),
            Some(32)
        );

        let (body, _) = encode_on(
            Wire::ChatCompletions,
            "gpt-5-miniextra",
            IrSampling::patch(|sampling| {
                sampling.max_tokens = Some(32);
                sampling.logprobs = Some(true);
            }),
        );
        assert_eq!(
            body.get("logprobs").and_then(Value::as_bool),
            Some(true),
            "{body}"
        );
        assert!(body.get("max_completion_tokens").is_some(), "{body}");

        let (body, _) = encode_on(
            Wire::ChatCompletions,
            "o3-miniv2",
            IrSampling::patch(|sampling| {
                sampling.stop = vec!["END".into()];
                sampling.max_tokens = Some(32);
            }),
        );
        assert_eq!(body.get("stop"), Some(&json!(["END"])), "{body}");
        assert_eq!(
            body.get("max_completion_tokens").and_then(Value::as_u64),
            Some(32),
            "{body}"
        );

        let (body, _) = encode_on(
            Wire::ChatCompletions,
            "o30",
            IrSampling::patch(|sampling| {
                sampling.stop = vec!["END".into()];
                sampling.max_tokens = Some(32);
            }),
        );
        assert_eq!(body.get("stop"), Some(&json!(["END"])), "{body}");
        assert_eq!(
            body.get("max_tokens").and_then(Value::as_u64),
            Some(32),
            "{body}"
        );
        assert!(body.get("max_completion_tokens").is_none(), "{body}");

        assert_completion("o10", false);
    }

    #[test]
    fn gemini_level_lexicon_keeps_xhigh_and_drops_none_and_max() {
        assert_eq!(
            super::GEMINI_THINKING_LEVELS,
            ["low", "medium", "high", "minimal", "xhigh"]
        );
        for effort in ["xhigh", "x-high"] {
            let (body, report) = encode_on(
                Wire::Gemini,
                "gemini-3-pro",
                IrSampling::patch(|sampling| {
                    sampling.reasoning_effort = Some(effort.into());
                }),
            );
            assert_eq!(
                thinking_config(&body)
                    .get("thinkingLevel")
                    .and_then(Value::as_str),
                Some("xhigh"),
                "{effort} {body}"
            );
            assert_no_detail(&report, "unmapped effort");
        }
        for effort in ["none", "max"] {
            let (body, report) = encode_on(
                Wire::Gemini,
                "gemini-3-pro",
                IrSampling::patch(|sampling| {
                    sampling.reasoning_effort = Some(effort.into());
                }),
            );
            assert_ne!(
                thinking_config(&body)
                    .get("thinkingLevel")
                    .and_then(Value::as_str),
                Some(effort),
                "{body}"
            );
            assert_event(
                &report,
                "sampling.reasoning_effort",
                LossAction::Drop,
                "unmapped effort",
            );
        }
    }

    fn markdown_cell(markdown: &str, row_label: &str, column: usize) -> String {
        for line in markdown.lines() {
            let parts: Vec<&str> = line.split('|').collect();
            if parts.len() > column && parts[1].trim() == row_label {
                return parts[column].trim().to_string();
            }
        }
        panic!("no row {row_label}");
    }

    #[test]
    fn consume_thinking_cells_match_matrix() {
        let notes = include_str!("../../../../docs/CONSUME.md");
        let max_cell = markdown_cell(notes, "`max_reasoning_tokens`", 2);
        let generated = super::consume_max_reasoning_tokens_cell();
        assert_eq!(max_cell, generated);
        let exact = "`thinking.budget_tokens` for models that still take an enabled budget, including Haiku 4.5 (`claude-haiku-4-5` and `claude-haiku-4-5-20251001`). Opus 4.7, Opus 4.8, Opus 5, Sonnet 5, Fable 5, Mythos 5, Haiku 5.5, Opus 5.5, Sonnet 5.5, Opus 5.6, and Sonnet 5.6 write `thinking.type` adaptive and omit `budget_tokens`. The loss detail is `model rejects thinking.type enabled`. Opus 4.6 and Sonnet 4.6 also write adaptive and omit `budget_tokens` because that budget is deprecated. The loss detail is `model should use adaptive thinking`, not `model rejects thinking.type enabled`. Fable 5, Mythos 5, Opus 5.5, Opus 5.6, and Sonnet 5.6 omit `thinking` when `include_thoughts` is false. The loss detail is `model rejects thinking.type disabled`. Sonnet 5.5 writes `thinking.type` between_tools when `include_thoughts` is false. Opus 4.7, Opus 4.8, Opus 5, Sonnet 5, Haiku 5.5, Opus 4.6, and Sonnet 4.6 still write `thinking.type` disabled. That omit, between_tools, or disabled result holds only when `messages_thinking` is not a native `adaptive` or `between_tools` object. A suffix that starts with `-` is the same family, including a date. `claude-fable-5-1` and `claude-fable-5-2` are their own rows for sampling and follow Fable 5 for the thinking object. `claude-mythos-5-1` and `claude-mythos-5-2` are their own rows for sampling and follow Mythos 5 for the thinking object. A `-` immediately before the family is the same family (`sxs-claude-fable-5`). `claude-opus-4-70` is not Opus 4.7. `claude-opus-4-60` is not Opus 4.6. `claude-haiku-50` and `claude-haiku-5` are not Haiku 5.5. `claude-fable-50` and `myclaude-fable-5` are not Fable 5. `claude-opus-5-50` is not Opus 5.5 or Opus 5.6. `claude-sonnet-5-50` is not Sonnet 5.5 or Sonnet 5.6. `claude-fable-5-10` is not Fable 5.1.";
        assert_eq!(generated, exact);
        assert!(!generated.contains("follow Opus 5 and Sonnet 5 for that thinking object"));
        for id in [
            "claude-opus-4-70",
            "claude-opus-4-60",
            "claude-haiku-50",
            "claude-haiku-5",
            "claude-fable-50",
            "myclaude-fable-5",
            "claude-opus-5-50",
            "claude-sonnet-5-50",
            "claude-fable-5-10",
        ] {
            assert!(max_cell.contains(id), "{id}");
        }
        assert!(!max_cell.contains("Opus 4.7, Opus 4.8, Opus 5, and Sonnet 5 write"));
        let include_exact = "`thinking.type` is `enabled`, `adaptive`, `between_tools`, or `disabled`. Fable 5, Mythos 5, Opus 5.5, Opus 5.6, and Sonnet 5.6 omit the object instead of writing `disabled` (`model rejects thinking.type disabled`). Sonnet 5.5 writes `thinking.type` between_tools instead of `disabled`. A caller `messages_thinking` object whose type is `adaptive` or `between_tools` is copied and is not rewritten, so those results do not apply, and `include_thoughts` is dropped (`native thinking object`). Fable 5.1, Fable 5.2, Mythos 5.1, and Mythos 5.2 follow Fable 5 and Mythos 5 for that object.";
        assert_eq!(super::consume_include_thoughts_cell(), include_exact);
        assert_eq!(
            markdown_cell(notes, "`include_thoughts`", 2),
            super::consume_include_thoughts_cell()
        );
        let effort_exact = "`output_config.effort` when the trimmed string is non-empty. It is left unset when `include_thoughts` is false and the body writes `thinking.type` disabled, or when `include_thoughts` is false and a copied native object stays `adaptive` or `between_tools` on a model that would write `disabled`, dropping effort (`thinking disabled`), while models that omit `thinking` or write `between_tools` still write effort and do not rewrite that object. Fable 5, Mythos 5, Opus 5.5, Opus 5.6, and Sonnet 5.6 still write `output_config.effort` when `include_thoughts` is false, because they omit `thinking` instead. Sonnet 5.5 still writes `output_config.effort` when `include_thoughts` is false, because it writes `between_tools` instead of `disabled`. When Opus 4.6 and Sonnet 4.6 write the field, a trimmed effort that compares equal to `xhigh` in ASCII case-insensitive compare is written as `max`. The loss detail is `model rejects effort xhigh`. Any other effort, and any model whose effort column is blank, is written trimmed and unchanged, including `xhigh`.";
        assert_eq!(super::consume_reasoning_effort_cell(), effort_exact);
        assert_eq!(
            markdown_cell(notes, "`reasoning_effort`", 2),
            super::consume_reasoning_effort_cell()
        );
        let digits = MATRIX.iter().find_map(|row| match row.kind {
            MatchKind::GeminiGeneration { digits } => Some(digits),
            _ => None,
        });
        assert_eq!(digits, Some("2"));
        let gemini = markdown_cell(notes, "`max_reasoning_tokens`", 3);
        assert!(gemini.contains("exactly `2`"), "{gemini}");
        let gemini_max_exact = "`thinkingBudget` when `thinking_budget` is unset and no `thinkingLevel` is parsed. Gemini 2.x keeps that budget and drops the level. Generation 2 means the digits after `gemini-` are exactly `2`, including a `-` immediately before `gemini-`. On `gemini-3.5-flash`, `gemini-3.5-flash-lite`, `gemini-3.1-pro`, `gemini-3.1-flash-lite`, and `gemini-3-flash`, a trimmed effort of `xhigh` or `x-high` is parsed as a level and then omitted. The paired budget is dropped before that omit. The budget detail is `thinking_budget and thinking_level are not supported together`. The level detail is `model rejects thinkingLevel xhigh`. The body has neither `thinkingBudget` nor `thinkingLevel`. Every other model drops the budget when a level is written. `gemini-3-pro` still writes `thinkingLevel` `xhigh`.";
        assert_eq!(
            super::consume_gemini_max_reasoning_tokens_cell(),
            gemini_max_exact
        );
        assert_eq!(gemini, super::consume_gemini_max_reasoning_tokens_cell());
        let gemini_effort_exact = "`thinkingLevel` for `low`, `medium`, `high`, `minimal`, and `xhigh`. Gemini 2.x drops the level. `gemini-3.5-flash`, `gemini-3.5-flash-lite`, `gemini-3.1-pro`, `gemini-3.1-flash-lite`, and `gemini-3-flash` omit `thinkingLevel` when the trimmed effort is `xhigh` or `x-high`. The loss detail is `model rejects thinkingLevel xhigh`. That omit does not rewrite `xhigh` to `high` and does not write `thinkingBudget`. A paired budget is dropped first, with detail `thinking_budget and thinking_level are not supported together`, so the body has neither field. Every other model drops `thinkingBudget` when the level is written. `gemini-3-pro` and `gemini-3.50` still write `thinkingLevel` `xhigh`. `gemini-3.50` is not `gemini-3.5-flash`. `gemini-3-flash-preview` matches `gemini-3-flash`. `gemini-3.1-pro-preview` matches `gemini-3.1-pro`. Any other nonempty effort is not written.";
        assert_eq!(
            super::consume_gemini_reasoning_effort_cell(),
            gemini_effort_exact
        );
        assert_eq!(
            markdown_cell(notes, "`reasoning_effort`", 3),
            super::consume_gemini_reasoning_effort_cell()
        );
        let paragraph = "Changing Messages `thinking` from `type` `enabled` with `budget_tokens` to `type` `adaptive`, omitting `thinking` when `include_thoughts` is false, or replacing `thinking.type` `disabled` with no `thinking` key or with `type` `between_tools`, changes the request body. Dropping `temperature`, `top_p`, or `top_k`, writing `max` instead of `xhigh`, or sending `tool_choice` `auto` instead of `any` or `tool` on Opus 5.6 and Sonnet 5.6, changes the body too. Sonnet 5.5 and the Fable and Mythos rows already sent that `auto`. Their tool body is not a new miss. The first request after that change misses the prompt cache. That miss is accepted.";
        assert!(notes.contains(paragraph));
        assert!(notes.contains("model-matrix.md"));
        let proxy = include_str!("../../../../examples/proxy.md");
        let proxy_paragraph = "Claude Opus 5.5, Opus 5.6, Sonnet 5.5, Sonnet 5.6, Fable 5, and Mythos 5 reject a forced Messages tool choice. The stems are `claude-opus-5-5`, `claude-opus-5-6`, `claude-sonnet-5-5`, `claude-sonnet-5-6`, `claude-fable-5`, and `claude-mythos-5`. A dated suffix and a `-` immediately before the stem are the same family. `claude-fable-5`, `claude-fable-5-1`, and `claude-fable-5-2` all match a forced-tool row, and the same is true for Mythos. `claude-fable-5-10` matches Fable 5 and not Fable 5.1. `claude-opus-5-50` matches Opus 5 and not Opus 5.5 or Opus 5.6. `claude-fable-50` does not match. A Chat `function` choice or a `required` choice for those stems is sent as `{\"type\":\"auto\"}`. The tool list stays. `disable_parallel_tool_use` stays when the request set it. `auto` and `none` stay as encoded. A Vertex `@` date and one `anthropic.` or `/` provider prefix count as that family. Haiku, including Haiku 5.5, and `claude-opus-5` still receive the forced choice. `--dump-loss` prints `degrade sampling.tool_choice: model forces tool_choice auto` on stderr. The HTTP body stays the Messages JSON.";
        assert!(proxy.contains(proxy_paragraph), "{proxy}");
        assert!(proxy.contains("claude-fable-5"));
        assert!(proxy.contains("claude-mythos-5"));
        assert!(proxy.contains("claude-fable-50"));
        assert!(proxy.contains("Haiku 5.5"));
        assert!(proxy.contains("claude-opus-5-6"));
        assert!(proxy.contains("claude-sonnet-5-6"));
        assert!(proxy.contains("claude-opus-5-50"));
        let ir = include_str!("../ir/mod.rs");
        assert!(ir.contains(MODEL_REJECTS_ENABLED_THINKING));
        assert!(ir.contains(MODEL_SHOULD_USE_ADAPTIVE_THINKING));
        assert!(ir.contains("model rejects temperature"));
        assert!(ir.contains("model rejects effort xhigh"));
        assert!(ir.contains("between_tools"));
        assert!(ir.contains("Opus 5.6"));
        assert!(ir.contains("Sonnet 5.5"));
        assert!(ir.contains("Fable 5"));
        assert!(ir.contains("Haiku 5.5"));
        assert!(ir.contains("gpt-5-20"));
    }

    #[test]
    fn model_matrix_md_matches_renderer() {
        let doc = include_str!("../../../../docs/model-matrix.md");
        let start_tag = "<!-- model-matrix:start -->";
        let end_tag = "<!-- model-matrix:end -->";
        let start = doc.find(start_tag).expect("start marker") + start_tag.len();
        let end = doc[start..].find(end_tag).expect("end marker") + start;
        let region = doc[start..end].trim();
        let rendered = super::render_model_matrix_markdown();
        let outside = format!(
            "{}{}",
            &doc[..doc.find(start_tag).expect("start")],
            &doc[end + end_tag.len()..]
        );
        assert!(
            outside.contains("The matrix does not discover brand-new vendor models by itself."),
            "{outside}"
        );
        if region != rendered.trim() {
            let path = std::env::temp_dir().join("model-matrix-rendered.md");
            std::fs::write(&path, &rendered).expect("write render");
            panic!("marker region drifted, rendered at {}", path.display());
        }
    }

    fn assert_three_rejects(report: &LossReport) {
        assert_event(
            report,
            "sampling.temperature",
            LossAction::Drop,
            super::MODEL_REJECTS_TEMPERATURE,
        );
        assert_event(
            report,
            "sampling.top_p",
            LossAction::Drop,
            super::MODEL_REJECTS_TOP_P,
        );
        assert_event(
            report,
            "sampling.top_k",
            LossAction::Drop,
            super::MODEL_REJECTS_TOP_K,
        );
        assert_no_detail(report, "temperature and top_p cannot both be specified");
        assert_no_detail(report, "thinking omits temperature");
        assert_no_detail(report, "thinking omits top_p");
        assert_no_detail(report, "thinking omits top_k");
    }

    fn assert_kept_sampling(model: &str, body: &Value, report: &LossReport) {
        assert!(near(body, "temperature", 0.2), "{model} {body}");
        assert_eq!(
            body.get("top_k").and_then(Value::as_u64),
            Some(5),
            "{model} {body}"
        );
        assert!(body.get("top_p").is_none(), "{model} {body}");
        assert_event(
            report,
            "sampling.top_p",
            LossAction::Drop,
            "temperature and top_p cannot both be specified",
        );
        assert_no_detail(report, super::MODEL_REJECTS_TEMPERATURE);
    }

    fn assert_no_preserve_effort(report: &LossReport) {
        assert!(
            report.events.iter().all(|event| {
                !(event.path == "sampling.reasoning_effort" && event.action == LossAction::Preserve)
            }),
            "{report:?}"
        );
    }

    fn sampling_fields(include_top_p: bool) -> IrSampling {
        IrSampling::patch(|sampling| {
            sampling.thinking_budget = Some(2048);
            sampling.reasoning_effort = Some("high".into());
            sampling.temperature = Some(0.2);
            sampling.top_k = Some(5);
            if include_top_p {
                sampling.top_p = Some(0.9);
            }
        })
    }

    #[test]
    fn messages_opus_5_6_thoughts_off_does_not_write_disabled() {
        let sampling = IrSampling::patch(|sampling| {
            sampling.include_thoughts = Some(false);
            sampling.reasoning_effort = Some("high".into());
        });
        for model in [
            "claude-opus-5-6",
            "sxs-claude-opus-5-6",
            "claude-sonnet-5-6",
            "claude-opus-5-6-20260101",
        ] {
            let (body, report) = encode_messages(model, sampling.clone());
            assert!(body.get("thinking").is_none(), "{model} {body}");
            assert_eq!(
                body.pointer("/output_config/effort")
                    .and_then(Value::as_str),
                Some("high"),
                "{model} {body}"
            );
            assert_event(
                &report,
                "sampling.include_thoughts",
                LossAction::Drop,
                MODEL_REJECTS_DISABLED_THINKING,
            );
            assert_event(
                &report,
                "sampling.reasoning_effort",
                LossAction::Preserve,
                "messages output_config.effort",
            );
            assert_no_detail(&report, "thinking disabled");
        }
        for model in [
            "claude-opus-5",
            "claude-sonnet-5",
            "claude-haiku-5-5",
            "claude-opus-4-6",
            "claude-sonnet-4-6",
            "claude-opus-5-50",
            "claude-sonnet-5-50",
        ] {
            let (body, report) = encode_messages(model, sampling.clone());
            assert_eq!(
                body.get("thinking"),
                Some(&json!({"type": "disabled"})),
                "{model} {body}"
            );
            assert!(
                body.pointer("/output_config/effort").is_none(),
                "{model} {body}"
            );
            assert_event(
                &report,
                "sampling.reasoning_effort",
                LossAction::Drop,
                "thinking disabled",
            );
        }
    }

    #[test]
    fn messages_opus_5_6_required_tool_is_auto() {
        for model in [
            "claude-opus-5-6",
            "sxs-claude-opus-5-6",
            "claude-sonnet-5-6",
        ] {
            for choice in [
                IrToolChoice::Required,
                IrToolChoice::Named("get_weather".into()),
            ] {
                let (body, report) = encode_messages(
                    model,
                    IrSampling::patch(|sampling| {
                        sampling.max_tokens = Some(16);
                        sampling.tool_choice = choice;
                    }),
                );
                assert_eq!(
                    body.pointer("/tool_choice/type").and_then(Value::as_str),
                    Some("auto"),
                    "{model} {body}"
                );
                assert!(body.pointer("/tool_choice/name").is_none(), "{model}");
                let events = tool_events(&report);
                assert_eq!(events.len(), 1, "{model} {report:?}");
                assert_eq!(events[0].action, LossAction::Degrade);
                assert_eq!(events[0].detail, MODEL_FORCES_TOOL_CHOICE_AUTO);
                assert_no_detail(&report, "thinking forces tool_choice auto");
            }
        }
        for model in ["claude-opus-5", "claude-sonnet-5", "claude-opus-5-50"] {
            let (required, required_report) = encode_messages(
                model,
                IrSampling::patch(|sampling| {
                    sampling.max_tokens = Some(16);
                    sampling.tool_choice = IrToolChoice::Required;
                }),
            );
            assert_eq!(
                required.get("tool_choice"),
                Some(&json!({"type": "any"})),
                "{model} {required}"
            );
            assert!(tool_events(&required_report).is_empty(), "{model}");
            let (named, named_report) = encode_messages(
                model,
                IrSampling::patch(|sampling| {
                    sampling.max_tokens = Some(16);
                    sampling.tool_choice = IrToolChoice::Named("get_weather".into());
                }),
            );
            assert_eq!(
                named.get("tool_choice"),
                Some(&json!({"type": "tool", "name": "get_weather"})),
                "{model} {named}"
            );
            assert!(tool_events(&named_report).is_empty(), "{model}");
        }
        let (auto_body, auto_report) = encode_messages(
            "claude-opus-5-6",
            IrSampling::patch(|sampling| {
                sampling.max_tokens = Some(16);
                sampling.tool_choice = IrToolChoice::Auto;
            }),
        );
        assert!(auto_body.get("tool_choice").is_none(), "{auto_body}");
        assert!(tool_events(&auto_report).is_empty(), "{auto_report:?}");
        let (none_body, none_report) = encode_messages(
            "claude-opus-5-6",
            IrSampling::patch(|sampling| {
                sampling.max_tokens = Some(16);
                sampling.tool_choice = IrToolChoice::None;
            }),
        );
        assert_eq!(
            none_body.get("tool_choice"),
            Some(&json!({"type": "none"})),
            "{none_body}"
        );
        assert!(tool_events(&none_report).is_empty(), "{none_report:?}");
        let (parallel, parallel_report) = encode_messages(
            "claude-opus-5-6",
            IrSampling::patch(|sampling| {
                sampling.tool_choice = IrToolChoice::Named("get_weather".into());
                sampling.parallel_tool_calls = Some(false);
            }),
        );
        assert_eq!(
            parallel
                .pointer("/tool_choice/type")
                .and_then(Value::as_str),
            Some("auto"),
            "{parallel}"
        );
        assert_eq!(
            parallel.pointer("/tool_choice/disable_parallel_tool_use"),
            Some(&json!(true)),
            "{parallel}"
        );
        assert!(
            parallel.pointer("/tool_choice/name").is_none(),
            "{parallel}"
        );
        let events = tool_events(&parallel_report);
        assert_eq!(events.len(), 1, "{parallel_report:?}");
        assert_eq!(events[0].action, LossAction::Degrade);
        assert_eq!(events[0].detail, MODEL_FORCES_TOOL_CHOICE_AUTO);
        let (budget, budget_report) = encode_messages(
            "claude-opus-5-6",
            IrSampling::patch(|sampling| {
                sampling.thinking_budget = Some(2048);
                sampling.tool_choice = IrToolChoice::Required;
            }),
        );
        assert_eq!(
            budget.pointer("/thinking/type").and_then(Value::as_str),
            Some("adaptive"),
            "{budget}"
        );
        assert_eq!(
            budget.pointer("/tool_choice/type").and_then(Value::as_str),
            Some("auto"),
            "{budget}"
        );
        let events = tool_events(&budget_report);
        assert_eq!(events.len(), 1, "{budget_report:?}");
        assert_eq!(events[0].detail, MODEL_FORCES_TOOL_CHOICE_AUTO);
        assert_no_detail(&budget_report, "thinking forces tool_choice auto");

        let sampling = IrSampling::patch(|sampling| {
            sampling.max_tokens = Some(16);
            sampling.tool_choice = IrToolChoice::Required;
        });
        let (mut bytes, mut report, ir) = encode_raw("claude-opus-5-6", sampling.clone());
        crate::restore_same_wire_messages_tool_choice(
            Wire::Messages,
            Wire::Messages,
            &ir,
            &mut bytes,
            &mut report,
        );
        let restored: Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(
            restored.get("tool_choice"),
            Some(&json!({"type": "any"})),
            "{restored}"
        );
        assert!(tool_events(&report).is_empty(), "{report:?}");
        let (mut bytes, mut report, ir) = encode_raw("claude-opus-5-6", sampling);
        crate::restore_same_wire_messages_tool_choice(
            Wire::ChatCompletions,
            Wire::Messages,
            &ir,
            &mut bytes,
            &mut report,
        );
        let stayed: Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(
            stayed.pointer("/tool_choice/type").and_then(Value::as_str),
            Some("auto"),
            "{stayed}"
        );
        let events = tool_events(&report);
        assert_eq!(events.len(), 1, "{report:?}");
        assert_eq!(events[0].detail, MODEL_FORCES_TOOL_CHOICE_AUTO);
    }

    #[test]
    fn messages_opus_5_6_omits_sampling() {
        let sampling = IrSampling::patch(|sampling| {
            sampling.include_thoughts = Some(true);
            sampling.thinking_budget = Some(65536);
            sampling.reasoning_effort = Some("xhigh".into());
            sampling.temperature = Some(0.2);
            sampling.top_p = Some(0.9);
            sampling.top_k = Some(5);
        });
        for model in [
            "claude-opus-5-6",
            "sxs-claude-opus-5-6",
            "claude-sonnet-5-6",
            "claude-sonnet-5-6-20260101",
        ] {
            let (body, report) = encode_messages(model, sampling.clone());
            assert_eq!(
                body.get("thinking"),
                Some(&json!({"type": "adaptive"})),
                "{model} {body}"
            );
            assert!(body.get("temperature").is_none(), "{model}");
            assert!(body.get("top_p").is_none(), "{model}");
            assert!(body.get("top_k").is_none(), "{model}");
            assert_eq!(
                body.pointer("/output_config/effort")
                    .and_then(Value::as_str),
                Some("xhigh"),
                "{model} {body}"
            );
            assert_event(
                &report,
                "sampling.thinking_budget",
                LossAction::Drop,
                MODEL_REJECTS_ENABLED_THINKING,
            );
            assert_three_rejects(&report);
            assert_event(
                &report,
                "sampling.reasoning_effort",
                LossAction::Preserve,
                "messages output_config.effort",
            );
            assert_no_detail(&report, super::MODEL_REJECTS_EFFORT_XHIGH);
            assert_no_detail(&report, "unmapped effort");
        }
    }

    #[test]
    fn messages_opus_5_5_thoughts_off_does_not_write_disabled() {
        let sampling = IrSampling::patch(|sampling| {
            sampling.include_thoughts = Some(false);
            sampling.thinking_budget = Some(2048);
            sampling.max_reasoning_tokens = Some(2048);
            sampling.reasoning_effort = Some("high".into());
            sampling.temperature = Some(0.2);
            sampling.top_k = Some(5);
        });
        for model in [
            "claude-opus-5-5",
            "sxs-claude-opus-5-5",
            "claude-opus-5-5-20260101",
            "CLAUDE-OPUS-5-5",
        ] {
            let (body, report) = encode_messages(model, sampling.clone());
            assert!(body.get("thinking").is_none(), "{model} {body}");
            assert_eq!(
                body.pointer("/output_config/effort")
                    .and_then(Value::as_str),
                Some("high"),
                "{model} {body}"
            );
            assert!(near(&body, "temperature", 0.2), "{model} {body}");
            assert_eq!(
                body.get("top_k").and_then(Value::as_u64),
                Some(5),
                "{model}"
            );
            for path in [
                "sampling.include_thoughts",
                "sampling.thinking_budget",
                "sampling.max_reasoning_tokens",
            ] {
                assert_event(
                    &report,
                    path,
                    LossAction::Drop,
                    MODEL_REJECTS_DISABLED_THINKING,
                );
            }
            assert_event(
                &report,
                "sampling.reasoning_effort",
                LossAction::Preserve,
                "messages output_config.effort",
            );
            assert_no_detail(&report, super::MODEL_REJECTS_TEMPERATURE);
            assert_no_detail(&report, "thinking disabled");
            assert_ne!(
                body.pointer("/thinking/type").and_then(Value::as_str),
                Some("between_tools"),
                "{model}"
            );
        }
        let (body, report) = encode_messages("claude-opus-5-50", sampling);
        assert_eq!(
            body.get("thinking"),
            Some(&json!({"type": "disabled"})),
            "{body}"
        );
        assert!(body.pointer("/output_config/effort").is_none(), "{body}");
        assert_event(
            &report,
            "sampling.reasoning_effort",
            LossAction::Drop,
            "thinking disabled",
        );
        assert!(body.get("temperature").is_none(), "{body}");
        assert!(body.get("top_k").is_none(), "{body}");
        assert_event(
            &report,
            "sampling.temperature",
            LossAction::Drop,
            super::MODEL_REJECTS_TEMPERATURE,
        );
        assert_event(
            &report,
            "sampling.top_k",
            LossAction::Drop,
            super::MODEL_REJECTS_TOP_K,
        );
        assert_no_detail(&report, "thinking omits temperature");
        assert_no_detail(&report, "thinking omits top_k");
    }

    #[test]
    fn messages_sonnet_5_5_thoughts_off_is_between_tools() {
        let sampling = IrSampling::patch(|sampling| {
            sampling.include_thoughts = Some(false);
            sampling.thinking_budget = Some(2048);
            sampling.max_reasoning_tokens = Some(2048);
            sampling.reasoning_effort = Some("high".into());
        });
        let between = json!({"type": "between_tools"});
        for model in [
            "claude-sonnet-5-5",
            "sxs-claude-sonnet-5-5",
            "us.anthropic.claude-sonnet-5-5-v1:0",
        ] {
            let (body, report) = encode_messages(model, sampling.clone());
            assert_eq!(body.get("thinking"), Some(&between), "{model} {body}");
            assert!(body.pointer("/thinking/budget_tokens").is_none(), "{model}");
            assert_eq!(
                body.pointer("/output_config/effort")
                    .and_then(Value::as_str),
                Some("high"),
                "{model} {body}"
            );
            assert_event(
                &report,
                "sampling.include_thoughts",
                LossAction::Preserve,
                "messages thinking",
            );
            for path in ["sampling.thinking_budget", "sampling.max_reasoning_tokens"] {
                assert_event(
                    &report,
                    path,
                    LossAction::Drop,
                    super::BETWEEN_TOOLS_OMITS_BUDGET,
                );
            }
            assert_event(
                &report,
                "sampling.reasoning_effort",
                LossAction::Preserve,
                "messages output_config.effort",
            );
            assert_no_detail(&report, "thinking disabled");
            assert_no_detail(&report, MODEL_REJECTS_DISABLED_THINKING);
            let (xhigh_body, xhigh_report) = encode_messages(
                model,
                IrSampling::patch(|sampling| {
                    sampling.include_thoughts = Some(false);
                    sampling.reasoning_effort = Some("xhigh".into());
                }),
            );
            assert_eq!(
                xhigh_body.get("thinking"),
                Some(&between),
                "{model} {xhigh_body}"
            );
            assert_eq!(
                xhigh_body
                    .pointer("/output_config/effort")
                    .and_then(Value::as_str),
                Some("xhigh"),
                "{model} {xhigh_body}"
            );
            assert_event(
                &xhigh_report,
                "sampling.reasoning_effort",
                LossAction::Preserve,
                "messages output_config.effort",
            );
            assert_no_detail(&xhigh_report, super::MODEL_REJECTS_EFFORT_XHIGH);
        }
        for model in ["claude-sonnet-5", "claude-sonnet-5-50"] {
            let (body, _) = encode_messages(model, sampling.clone());
            assert_eq!(
                body.get("thinking"),
                Some(&json!({"type": "disabled"})),
                "{model} {body}"
            );
            assert!(
                body.pointer("/output_config/effort").is_none(),
                "{model} {body}"
            );
        }
    }

    #[test]
    fn messages_sonnet_5_5_omits_sampling() {
        for model in ["claude-sonnet-5-5", "sxs-claude-sonnet-5-5"] {
            let (body, report) = encode_messages(model, sampling_fields(true));
            assert_eq!(
                body.pointer("/thinking/type").and_then(Value::as_str),
                Some("adaptive"),
                "{model} {body}"
            );
            assert!(body.pointer("/thinking/budget_tokens").is_none(), "{model}");
            assert!(body.get("temperature").is_none(), "{model}");
            assert!(body.get("top_p").is_none(), "{model}");
            assert!(body.get("top_k").is_none(), "{model}");
            assert_eq!(
                body.pointer("/output_config/effort")
                    .and_then(Value::as_str),
                Some("high"),
                "{model}"
            );
            assert_three_rejects(&report);
            let (off, off_report) = encode_messages(
                model,
                IrSampling::patch(|sampling| {
                    sampling.include_thoughts = Some(false);
                    sampling.reasoning_effort = Some("high".into());
                    sampling.temperature = Some(0.2);
                    sampling.top_p = Some(0.9);
                    sampling.top_k = Some(5);
                }),
            );
            assert_eq!(
                off.get("thinking"),
                Some(&json!({"type": "between_tools"})),
                "{model} {off}"
            );
            assert_three_rejects(&off_report);
            assert_eq!(
                off.pointer("/output_config/effort").and_then(Value::as_str),
                Some("high"),
                "{model}"
            );
        }
    }

    fn assert_reject_adaptive(model: &str) {
        let (body, report) = encode_messages(model, sampling_fields(true));
        assert_eq!(
            body.pointer("/thinking/type").and_then(Value::as_str),
            Some("adaptive"),
            "{model} {body}"
        );
        assert!(body.pointer("/thinking/budget_tokens").is_none(), "{model}");
        assert!(body.get("temperature").is_none(), "{model} {body}");
        assert!(body.get("top_p").is_none(), "{model}");
        assert!(body.get("top_k").is_none(), "{model}");
        assert_three_rejects(&report);
    }

    #[test]
    fn messages_fable_5_2_omits_sampling() {
        for model in [
            "claude-fable-5-2",
            "sxs-claude-fable-5-2",
            "claude-fable-5-2-20260101",
        ] {
            assert_reject_adaptive(model);
        }
        let (native, native_report) = encode_messages(
            "claude-fable-5-2",
            IrSampling::patch(|sampling| {
                sampling.messages_thinking = Some(json!({"type": "adaptive"}));
                sampling.temperature = Some(0.2);
                sampling.top_k = Some(5);
            }),
        );
        assert_eq!(
            native.pointer("/thinking/type").and_then(Value::as_str),
            Some("adaptive"),
            "{native}"
        );
        assert!(native.get("temperature").is_none(), "{native}");
        assert!(native.get("top_k").is_none(), "{native}");
        assert_event(
            &native_report,
            "sampling.temperature",
            LossAction::Drop,
            super::MODEL_REJECTS_TEMPERATURE,
        );
        assert_event(
            &native_report,
            "sampling.top_k",
            LossAction::Drop,
            super::MODEL_REJECTS_TOP_K,
        );
        assert_no_detail(&native_report, "thinking omits temperature");
        let (named, named_report) = encode_messages(
            "claude-fable-5-2",
            IrSampling::patch(|sampling| {
                sampling.tool_choice = IrToolChoice::Named("get_weather".into());
                sampling.temperature = Some(0.2);
            }),
        );
        assert_eq!(
            named.get("tool_choice"),
            Some(&json!({"type": "auto"})),
            "{named}"
        );
        let events = tool_events(&named_report);
        assert_eq!(events.len(), 1, "{named_report:?}");
        assert_eq!(events[0].action, LossAction::Degrade);
        assert_eq!(events[0].detail, MODEL_FORCES_TOOL_CHOICE_AUTO);
        assert!(named.get("temperature").is_none(), "{named}");
        assert_event(
            &named_report,
            "sampling.temperature",
            LossAction::Drop,
            super::MODEL_REJECTS_TEMPERATURE,
        );
        let (off, off_report) = encode_messages(
            "claude-fable-5-2",
            IrSampling::patch(|sampling| {
                sampling.include_thoughts = Some(false);
                sampling.temperature = Some(0.2);
            }),
        );
        assert!(off.get("thinking").is_none(), "{off}");
        assert!(off.get("temperature").is_none(), "{off}");
        assert_event(
            &off_report,
            "sampling.temperature",
            LossAction::Drop,
            super::MODEL_REJECTS_TEMPERATURE,
        );
    }

    #[test]
    fn messages_fable_5_1_omits_sampling() {
        for model in [
            "claude-fable-5-1",
            "sxs-claude-fable-5-1",
            "publishers/anthropic/models/claude-fable-5-1@20260101",
            "claude-mythos-5-1",
        ] {
            assert_reject_adaptive(model);
        }
        for model in ["claude-fable-5-10", "claude-fable-5-1extra"] {
            let (body, report) = encode_messages(model, sampling_fields(true));
            assert_kept_sampling(model, &body, &report);
        }
    }

    #[test]
    fn messages_mythos_5_2_omits_sampling() {
        for model in [
            "claude-mythos-5-2",
            "sxs-claude-mythos-5-2",
            "claude-mythos-5-2-20260101",
        ] {
            assert_reject_adaptive(model);
        }
        for model in ["claude-mythos-5", "claude-mythos-5-10"] {
            let (body, report) = encode_messages(model, sampling_fields(true));
            assert_kept_sampling(model, &body, &report);
        }
    }

    #[test]
    fn messages_fable_5_still_sends_temperature() {
        for model in ["claude-fable-5", "claude-mythos-5"] {
            let (body, report) = encode_messages(model, sampling_fields(false));
            assert_eq!(
                body.pointer("/thinking/type").and_then(Value::as_str),
                Some("adaptive"),
                "{model} {body}"
            );
            assert!(near(&body, "temperature", 0.2), "{model} {body}");
            assert_eq!(
                body.get("top_k").and_then(Value::as_u64),
                Some(5),
                "{model}"
            );
            assert_no_detail(&report, super::MODEL_REJECTS_TEMPERATURE);
            assert_no_detail(&report, "thinking omits temperature");
            assert_no_detail(&report, "thinking omits top_k");
            let (off, off_report) = encode_messages(
                model,
                IrSampling::patch(|sampling| {
                    sampling.include_thoughts = Some(false);
                    sampling.temperature = Some(0.2);
                }),
            );
            assert!(off.get("thinking").is_none(), "{model} {off}");
            assert!(near(&off, "temperature", 0.2), "{model} {off}");
            assert_no_detail(&off_report, super::MODEL_REJECTS_TEMPERATURE);
        }
    }

    #[test]
    fn messages_concatenated_equal_stems_do_not_panic() {
        let model = "claude-opus-4-6-claude-opus-4-7";
        let policy = super::messages_policy(model);
        assert_eq!(policy.effort, MessagesEffort::XHighToMax, "{model}");
        let (body, _) = encode_messages(
            model,
            IrSampling::patch(|sampling| {
                sampling.include_thoughts = Some(true);
                sampling.reasoning_effort = Some("xhigh".into());
            }),
        );
        let effort = body
            .pointer("/output_config/effort")
            .and_then(Value::as_str);
        assert_eq!(effort, Some("max"), "{body}");
        assert_ne!(effort, Some("xhigh"), "{body}");
    }

    #[test]
    fn messages_opus_4_6_xhigh_effort_is_max() {
        let ids = [
            "claude-opus-4-6",
            "sxs-claude-opus-4-6",
            "claude-sonnet-4-6",
            "sxs-claude-sonnet-4-6",
            "claude-opus-4-6-20260101",
        ];
        let sampling = IrSampling::patch(|sampling| {
            sampling.include_thoughts = Some(true);
            sampling.thinking_budget = Some(65536);
            sampling.reasoning_effort = Some("xhigh".into());
            sampling.temperature = Some(0.2);
        });
        for model in ids {
            let (body, report) = encode_messages(model, sampling.clone());
            assert_eq!(
                body.get("thinking"),
                Some(&json!({"type": "adaptive"})),
                "{model} {body}"
            );
            assert_eq!(
                body.pointer("/output_config/effort")
                    .and_then(Value::as_str),
                Some("max"),
                "{model} {body}"
            );
            assert!(near(&body, "temperature", 0.2), "{model} {body}");
            assert_event(
                &report,
                "sampling.thinking_budget",
                LossAction::Drop,
                MODEL_SHOULD_USE_ADAPTIVE_THINKING,
            );
            assert_event(
                &report,
                "sampling.reasoning_effort",
                LossAction::Degrade,
                super::MODEL_REJECTS_EFFORT_XHIGH,
            );
            assert_no_preserve_effort(&report);
            assert_no_detail(&report, "unmapped effort");
            assert_no_detail(&report, super::MODEL_REJECTS_TEMPERATURE);
            assert_no_detail(&report, "thinking omits temperature");
        }
        for effort in ["low", "medium", "high", "max"] {
            for model in ids {
                let (body, report) = encode_messages(
                    model,
                    IrSampling::patch(|sampling| {
                        sampling.include_thoughts = Some(true);
                        sampling.thinking_budget = Some(2048);
                        sampling.reasoning_effort = Some(effort.into());
                    }),
                );
                assert_eq!(
                    body.pointer("/output_config/effort")
                        .and_then(Value::as_str),
                    Some(effort),
                    "{model} {effort} {body}"
                );
                assert_event(
                    &report,
                    "sampling.reasoning_effort",
                    LossAction::Preserve,
                    "messages output_config.effort",
                );
                assert_no_detail(&report, super::MODEL_REJECTS_EFFORT_XHIGH);
            }
        }
        let (alias, alias_report) = encode_messages(
            "claude-opus-4-6",
            IrSampling::patch(|sampling| {
                sampling.include_thoughts = Some(true);
                sampling.thinking_budget = Some(2048);
                sampling.reasoning_effort = Some("x-high".into());
            }),
        );
        assert_eq!(
            alias
                .pointer("/output_config/effort")
                .and_then(Value::as_str),
            Some("x-high"),
            "{alias}"
        );
        assert_event(
            &alias_report,
            "sampling.reasoning_effort",
            LossAction::Preserve,
            "messages output_config.effort",
        );
        assert_ne!(
            alias
                .pointer("/output_config/effort")
                .and_then(Value::as_str),
            Some("max")
        );
        assert_no_detail(&alias_report, super::MODEL_REJECTS_EFFORT_XHIGH);
        let (upper, upper_report) = encode_messages(
            "claude-opus-4-6",
            IrSampling::patch(|sampling| {
                sampling.include_thoughts = Some(true);
                sampling.thinking_budget = Some(2048);
                sampling.reasoning_effort = Some("XHIGH".into());
            }),
        );
        assert_eq!(
            upper
                .pointer("/output_config/effort")
                .and_then(Value::as_str),
            Some("max"),
            "{upper}"
        );
        assert_event(
            &upper_report,
            "sampling.reasoning_effort",
            LossAction::Degrade,
            super::MODEL_REJECTS_EFFORT_XHIGH,
        );
        let (off, off_report) = encode_messages(
            "claude-opus-4-6",
            IrSampling::patch(|sampling| {
                sampling.include_thoughts = Some(false);
                sampling.reasoning_effort = Some("xhigh".into());
            }),
        );
        assert_eq!(
            off.get("thinking"),
            Some(&json!({"type": "disabled"})),
            "{off}"
        );
        assert!(off.pointer("/output_config/effort").is_none(), "{off}");
        assert_event(
            &off_report,
            "sampling.reasoning_effort",
            LossAction::Drop,
            "thinking disabled",
        );
        assert_no_detail(&off_report, super::MODEL_REJECTS_EFFORT_XHIGH);
        let (native, native_report) = encode_messages(
            "claude-opus-4-6",
            IrSampling::patch(|sampling| {
                sampling.messages_thinking = Some(json!({"type": "adaptive"}));
                sampling.reasoning_effort = Some("xhigh".into());
            }),
        );
        assert_eq!(
            native.pointer("/thinking/type").and_then(Value::as_str),
            Some("adaptive"),
            "{native}"
        );
        assert_eq!(
            native
                .pointer("/output_config/effort")
                .and_then(Value::as_str),
            Some("max"),
            "{native}"
        );
        assert_event(
            &native_report,
            "sampling.reasoning_effort",
            LossAction::Degrade,
            super::MODEL_REJECTS_EFFORT_XHIGH,
        );
        assert_no_preserve_effort(&native_report);
        let (native_off, native_off_report) = encode_messages(
            "claude-opus-4-6",
            IrSampling::patch(|sampling| {
                sampling.messages_thinking = Some(json!({"type": "adaptive"}));
                sampling.include_thoughts = Some(false);
                sampling.reasoning_effort = Some("xhigh".into());
            }),
        );
        assert_eq!(
            native_off.pointer("/thinking/type").and_then(Value::as_str),
            Some("adaptive"),
            "{native_off}"
        );
        assert!(
            native_off.pointer("/output_config/effort").is_none(),
            "{native_off}"
        );
        assert_event(
            &native_off_report,
            "sampling.reasoning_effort",
            LossAction::Drop,
            "thinking disabled",
        );
        assert_no_detail(&native_off_report, super::MODEL_REJECTS_EFFORT_XHIGH);
        let (only, only_report) = encode_messages(
            "claude-opus-4-6",
            IrSampling::patch(|sampling| {
                sampling.reasoning_effort = Some("xhigh".into());
            }),
        );
        assert!(only.get("thinking").is_none(), "{only}");
        assert_eq!(
            only.pointer("/output_config/effort")
                .and_then(Value::as_str),
            Some("max"),
            "{only}"
        );
        assert_event(
            &only_report,
            "sampling.reasoning_effort",
            LossAction::Degrade,
            super::MODEL_REJECTS_EFFORT_XHIGH,
        );
        assert_no_preserve_effort(&only_report);
        for model in [
            "claude-opus-4-7",
            "claude-opus-4-8",
            "claude-opus-5",
            "claude-sonnet-5",
            "claude-fable-5",
            "claude-mythos-5",
            "claude-haiku-5-5",
            "claude-opus-5-6",
            "claude-opus-4-5",
            "claude-opus-4-60",
            "claude-opus-4-6extra",
        ] {
            let (body, report) = encode_messages(
                model,
                IrSampling::patch(|sampling| {
                    sampling.include_thoughts = Some(true);
                    sampling.thinking_budget = Some(2048);
                    sampling.reasoning_effort = Some("xhigh".into());
                }),
            );
            assert_eq!(
                body.pointer("/output_config/effort")
                    .and_then(Value::as_str),
                Some("xhigh"),
                "{model} {body}"
            );
            assert_no_detail(&report, super::MODEL_REJECTS_EFFORT_XHIGH);
        }
    }

    #[test]
    fn messages_fable_5_native_adaptive_thoughts_off_keeps_effort() {
        let (body, report) = encode_messages(
            "claude-fable-5",
            IrSampling::patch(|sampling| {
                sampling.messages_thinking = Some(json!({"type": "adaptive"}));
                sampling.include_thoughts = Some(false);
                sampling.reasoning_effort = Some("high".into());
            }),
        );
        assert_eq!(
            body.pointer("/thinking/type").and_then(Value::as_str),
            Some("adaptive"),
            "{body}"
        );
        assert_eq!(
            body.pointer("/output_config/effort")
                .and_then(Value::as_str),
            Some("high"),
            "{body}"
        );
        assert_no_detail(&report, "thinking disabled");
    }

    #[test]
    fn messages_sonnet_5_5_native_between_tools_thoughts_off_keeps_effort() {
        let (body, report) = encode_messages(
            "claude-sonnet-5-5",
            IrSampling::patch(|sampling| {
                sampling.messages_thinking = Some(json!({"type": "between_tools"}));
                sampling.include_thoughts = Some(false);
                sampling.reasoning_effort = Some("xhigh".into());
            }),
        );
        assert_eq!(
            body.pointer("/thinking/type").and_then(Value::as_str),
            Some("between_tools"),
            "{body}"
        );
        assert_eq!(
            body.pointer("/output_config/effort")
                .and_then(Value::as_str),
            Some("xhigh"),
            "{body}"
        );
        assert_no_detail(&report, "thinking disabled");
    }

    fn round_trip(
        model: &str,
        sampling: IrSampling,
    ) -> (Value, LossReport, IrRequest, Value, LossReport) {
        let (bytes, report, _) = encode_raw(model, sampling);
        let body = serde_json::from_slice(&bytes).expect("json");
        let (decoded, _) = crate::decode(Wire::Messages, &bytes).expect("decode");
        let (bytes2, report2) =
            crate::encode(Wire::Messages, &decoded, &messages_profile()).expect("encode");
        let body2 = serde_json::from_slice(&bytes2).expect("json");
        (body, report, decoded, body2, report2)
    }

    fn replay_disabled(model: &str) -> (IrRequest, Value, LossReport) {
        let raw = json!({
            "model": model,
            "max_tokens": 16,
            "messages": [{"role": "user", "content": "hi"}],
            "thinking": {"type": "disabled"},
        });
        let bytes = serde_json::to_vec(&raw).expect("bytes");
        let (decoded, _) = crate::decode(Wire::Messages, &bytes).expect("decode");
        let (out, report) =
            crate::encode(Wire::Messages, &decoded, &messages_profile()).expect("encode");
        (decoded, serde_json::from_slice(&out).expect("json"), report)
    }

    #[test]
    fn messages_off_switch_round_trip() {
        let (body, report, decoded, again, again_report) = round_trip(
            "claude-opus-5-5",
            IrSampling::patch(|sampling| {
                sampling.include_thoughts = Some(false);
                sampling.reasoning_effort = Some("high".into());
                sampling.temperature = Some(0.2);
            }),
        );
        assert!(body.get("thinking").is_none(), "{body}");
        assert_eq!(
            body.pointer("/output_config/effort")
                .and_then(Value::as_str),
            Some("high")
        );
        assert!(near(&body, "temperature", 0.2), "{body}");
        assert_event(
            &report,
            "sampling.include_thoughts",
            LossAction::Drop,
            MODEL_REJECTS_DISABLED_THINKING,
        );
        assert!(decoded.sampling.include_thoughts.is_none());
        assert!(decoded.sampling.messages_thinking.is_none());
        assert_eq!(decoded.sampling.reasoning_effort.as_deref(), Some("high"));
        assert!(
            decoded
                .sampling
                .temperature
                .is_some_and(|value| (value - 0.2).abs() < 1e-4)
        );
        assert!(again.get("thinking").is_none(), "{again}");
        assert!(near(&again, "temperature", 0.2), "{again}");
        assert_no_detail(&again_report, MODEL_REJECTS_DISABLED_THINKING);

        let (decoded, replayed, replay_report) = replay_disabled("claude-opus-5-5");
        assert_eq!(decoded.sampling.include_thoughts, Some(false));
        assert!(decoded.sampling.messages_thinking.is_none());
        assert!(replayed.get("thinking").is_none(), "{replayed}");
        assert_event(
            &replay_report,
            "sampling.include_thoughts",
            LossAction::Drop,
            MODEL_REJECTS_DISABLED_THINKING,
        );

        let (body, _, decoded, again, again_report) = round_trip(
            "claude-sonnet-5-5",
            IrSampling::patch(|sampling| {
                sampling.include_thoughts = Some(false);
                sampling.reasoning_effort = Some("high".into());
            }),
        );
        let between = json!({"type": "between_tools"});
        assert_eq!(body.get("thinking"), Some(&between), "{body}");
        assert_eq!(
            body.pointer("/output_config/effort")
                .and_then(Value::as_str),
            Some("high")
        );
        assert!(decoded.sampling.include_thoughts.is_none());
        assert_eq!(decoded.sampling.messages_thinking, Some(between.clone()));
        assert_eq!(decoded.sampling.reasoning_effort.as_deref(), Some("high"));
        assert_eq!(again.get("thinking"), Some(&between), "{again}");
        assert_event(
            &again_report,
            "sampling.messages_thinking",
            LossAction::Preserve,
            "messages thinking",
        );

        let (decoded, replayed, _) = replay_disabled("claude-sonnet-5-5");
        assert_eq!(decoded.sampling.include_thoughts, Some(false));
        assert_eq!(replayed.get("thinking"), Some(&between), "{replayed}");
        assert_ne!(
            replayed.pointer("/thinking/type").and_then(Value::as_str),
            Some("disabled")
        );

        let (body, report, decoded, again, again_report) = round_trip(
            "claude-fable-5-2",
            IrSampling::patch(|sampling| {
                sampling.thinking_budget = Some(2048);
                sampling.temperature = Some(0.2);
                sampling.top_k = Some(5);
            }),
        );
        assert_eq!(
            body.pointer("/thinking/type").and_then(Value::as_str),
            Some("adaptive"),
            "{body}"
        );
        assert!(body.get("temperature").is_none(), "{body}");
        assert!(body.get("top_k").is_none(), "{body}");
        assert_event(
            &report,
            "sampling.temperature",
            LossAction::Drop,
            super::MODEL_REJECTS_TEMPERATURE,
        );
        assert_event(
            &report,
            "sampling.top_k",
            LossAction::Drop,
            super::MODEL_REJECTS_TOP_K,
        );
        assert!(decoded.sampling.temperature.is_none());
        assert!(decoded.sampling.top_k.is_none());
        assert_eq!(
            decoded.sampling.messages_thinking,
            Some(json!({"type": "adaptive"}))
        );
        assert_eq!(
            again.pointer("/thinking/type").and_then(Value::as_str),
            Some("adaptive"),
            "{again}"
        );
        assert!(again.get("temperature").is_none(), "{again}");
        assert!(again.get("top_k").is_none(), "{again}");
        assert_no_detail(&again_report, super::MODEL_REJECTS_TEMPERATURE);

        let (body, report, decoded, again, again_report) = round_trip(
            "claude-opus-4-6",
            IrSampling::patch(|sampling| {
                sampling.include_thoughts = Some(true);
                sampling.thinking_budget = Some(2048);
                sampling.reasoning_effort = Some("xhigh".into());
            }),
        );
        assert_eq!(
            body.pointer("/output_config/effort")
                .and_then(Value::as_str),
            Some("max"),
            "{body}"
        );
        assert_event(
            &report,
            "sampling.reasoning_effort",
            LossAction::Degrade,
            super::MODEL_REJECTS_EFFORT_XHIGH,
        );
        assert_eq!(decoded.sampling.reasoning_effort.as_deref(), Some("max"));
        assert_eq!(
            again
                .pointer("/output_config/effort")
                .and_then(Value::as_str),
            Some("max"),
            "{again}"
        );
        assert_event(
            &again_report,
            "sampling.reasoning_effort",
            LossAction::Preserve,
            "messages output_config.effort",
        );
        assert_no_detail(&again_report, super::MODEL_REJECTS_EFFORT_XHIGH);

        for model in ["claude-haiku-5-5", "claude-opus-4-6"] {
            let (decoded, replayed, _) = replay_disabled(model);
            assert_eq!(decoded.sampling.include_thoughts, Some(false));
            assert_eq!(
                replayed.get("thinking"),
                Some(&json!({"type": "disabled"})),
                "{model} {replayed}"
            );
        }
    }

    #[test]
    fn old_family_slices_are_gone() {
        let messages = include_str!("messages.rs");
        assert!(!messages.contains("REJECTING_FAMILIES"));
        assert!(!messages.contains("messages_rejects_manual_thinking"));
        let files = [
            messages,
            include_str!("mod.rs"),
            include_str!("chat.rs"),
            include_str!("gemini.rs"),
            include_str!("responses.rs"),
            include_str!("converse.rs"),
        ];
        for needle in [
            "stop_unsupported_leaf",
            "gpt5_sampling_leaf_rejected",
            "max_completion_leaf",
            "gemini_generation_is_2",
        ] {
            for src in files {
                assert!(!src.contains(needle), "{needle}");
            }
        }
    }

    #[test]
    fn matrix_is_not_reexported() {
        let lib = include_str!("../lib.rs");
        assert!(!lib.contains("matrix"), "{lib}");
    }

    #[test]
    fn gemini_budget_only_matches_generation_column() {
        assert!(super::gemini_budget_only_from_rows(
            MATRIX,
            "gemini-2.5-flash"
        ));
        assert!(!super::gemini_budget_only_from_rows(MATRIX, "gemini-3-pro"));
        assert_eq!(
            super::chat_stop_from_rows(MATRIX, "o3-mini"),
            ChatStop::Send
        );
        assert_eq!(super::chat_stop_from_rows(MATRIX, "o3"), ChatStop::Drop);
    }

    fn assert_messages_sampling_omitted(model: &str) {
        let (body, report) = encode_messages(model, sampling_fields(true));
        assert_eq!(
            body.pointer("/thinking/type").and_then(Value::as_str),
            Some("adaptive"),
            "{model} {body}"
        );
        assert!(body.pointer("/thinking/budget_tokens").is_none(), "{model}");
        assert_eq!(
            body.pointer("/output_config/effort")
                .and_then(Value::as_str),
            Some("high"),
            "{model} {body}"
        );
        assert!(body.get("temperature").is_none(), "{model} {body}");
        assert!(body.get("top_p").is_none(), "{model} {body}");
        assert!(body.get("top_k").is_none(), "{model} {body}");
        assert_three_rejects(&report);
        let (off, off_report) = encode_messages(
            model,
            IrSampling::patch(|sampling| {
                sampling.include_thoughts = Some(false);
                sampling.temperature = Some(0.2);
                sampling.top_p = Some(0.9);
                sampling.top_k = Some(5);
            }),
        );
        assert_eq!(
            off.get("thinking"),
            Some(&json!({"type": "disabled"})),
            "{model} {off}"
        );
        assert!(off.pointer("/output_config/effort").is_none(), "{model}");
        assert!(off.get("temperature").is_none(), "{model} {off}");
        assert!(off.get("top_p").is_none(), "{model} {off}");
        assert!(off.get("top_k").is_none(), "{model} {off}");
        assert_three_rejects(&off_report);
    }

    #[test]
    fn messages_haiku_5_5_omits_sampling() {
        for model in [
            "claude-haiku-5-5",
            "sxs-claude-haiku-5-5",
            "claude-haiku-5-5-20260101",
        ] {
            assert_messages_sampling_omitted(model);
        }
    }

    #[test]
    fn messages_opus_4_7_omits_sampling() {
        for model in [
            "claude-opus-4-7",
            "claude-opus-4-7-20260101",
            "sxs-claude-opus-4-7",
            "claude-opus-4-8",
            "claude-opus-4-8-20260101",
            "sxs-claude-opus-4-8",
        ] {
            assert_messages_sampling_omitted(model);
        }
    }

    #[test]
    fn messages_opus_5_omits_sampling() {
        for model in [
            "claude-opus-5",
            "claude-opus-5-20260101",
            "sxs-claude-opus-5",
            "claude-opus-5-50",
        ] {
            assert_messages_sampling_omitted(model);
        }
    }

    #[test]
    fn messages_sonnet_5_omits_sampling() {
        for model in [
            "claude-sonnet-5",
            "claude-sonnet-5-20260101",
            "sxs-claude-sonnet-5",
            "claude-sonnet-5-50",
        ] {
            assert_messages_sampling_omitted(model);
        }
    }

    #[test]
    fn messages_opus_4_6_still_sends_temperature() {
        for model in [
            "claude-opus-4-6",
            "claude-sonnet-4-6",
            "claude-fable-5",
            "claude-mythos-5",
        ] {
            let (body, report) = encode_messages(model, sampling_fields(false));
            assert_eq!(
                body.pointer("/thinking/type").and_then(Value::as_str),
                Some("adaptive"),
                "{model} {body}"
            );
            assert!(near(&body, "temperature", 0.2), "{model} {body}");
            assert_eq!(
                body.get("top_k").and_then(Value::as_u64),
                Some(5),
                "{model}"
            );
            assert_no_detail(&report, super::MODEL_REJECTS_TEMPERATURE);
            assert_no_detail(&report, "thinking omits temperature");
        }
        for model in ["claude-opus-4-70", "claude-haiku-5-50"] {
            let (body, report) = encode_messages(
                model,
                IrSampling::patch(|sampling| {
                    sampling.include_thoughts = Some(false);
                    sampling.temperature = Some(0.2);
                    sampling.top_k = Some(5);
                }),
            );
            assert_eq!(
                body.pointer("/thinking/type").and_then(Value::as_str),
                Some("disabled"),
                "{model} {body}"
            );
            assert!(near(&body, "temperature", 0.2), "{model} {body}");
            assert_eq!(
                body.get("top_k").and_then(Value::as_u64),
                Some(5),
                "{model} {body}"
            );
            assert_no_detail(&report, super::MODEL_REJECTS_TEMPERATURE);
            assert_no_detail(&report, super::MODEL_REJECTS_TOP_P);
            assert_no_detail(&report, super::MODEL_REJECTS_TOP_K);
            assert_no_detail(&report, "thinking omits temperature");
        }
    }

    fn responses_effort(model: &str, effort: Option<&str>) -> (Value, LossReport) {
        encode_on(
            Wire::Responses,
            model,
            IrSampling::patch(|sampling| {
                sampling.temperature = Some(0.2);
                sampling.top_p = Some(0.9);
                sampling.top_logprobs = Some(2);
                if let Some(effort) = effort {
                    sampling.reasoning_effort = Some(effort.into());
                }
            }),
        )
    }

    fn assert_responses_sampling_omitted(model: &str, effort: &str) {
        let (body, report) = responses_effort(model, Some(effort));
        assert!(body.get("temperature").is_none(), "{model} {effort} {body}");
        assert!(body.get("top_p").is_none(), "{model} {body}");
        assert!(body.get("top_logprobs").is_none(), "{model} {body}");
        assert_event(
            &report,
            "sampling.temperature",
            LossAction::Drop,
            super::MODEL_REJECTS_TEMPERATURE_UNLESS_EFFORT_NONE,
        );
        assert_event(
            &report,
            "sampling.top_p",
            LossAction::Drop,
            super::MODEL_REJECTS_TOP_P_UNLESS_EFFORT_NONE,
        );
        assert_event(
            &report,
            "sampling.top_logprobs",
            LossAction::Drop,
            super::MODEL_REJECTS_TOP_LOGPROBS_UNLESS_EFFORT_NONE,
        );
        assert_no_detail(&report, super::MODEL_REJECTS_LOGPROBS_UNLESS_EFFORT_NONE);
        assert_no_detail(&report, super::MODEL_REJECTS_TOP_LOGPROBS);
    }

    #[test]
    fn responses_gpt_5_4_medium_omits_temperature() {
        for model in [
            "gpt-5.4",
            "sxs-gpt-5.4",
            "gpt-5.4-20260101",
            "xai/sxs-gpt-5.4",
        ] {
            for effort in ["medium", "low", "high"] {
                assert_responses_sampling_omitted(model, effort);
            }
        }
        let (body, report) = responses_effort("gpt-5.40", Some("medium"));
        assert!(near(&body, "temperature", 0.2), "{body}");
        assert!(near(&body, "top_p", 0.9), "{body}");
        assert_eq!(body.get("top_logprobs").and_then(Value::as_u64), Some(2));
        assert_no_detail(&report, super::MODEL_REJECTS_TEMPERATURE_UNLESS_EFFORT_NONE);
        assert_no_detail(&report, super::MODEL_REJECTS_LOGPROBS_UNLESS_EFFORT_NONE);
        assert_no_detail(
            &report,
            super::MODEL_REJECTS_TOP_LOGPROBS_UNLESS_EFFORT_NONE,
        );
    }

    #[test]
    fn responses_gpt_5_4_none_keeps_temperature() {
        for model in ["gpt-5.4", "sxs-gpt-5.4", "gpt-5.4-20260101"] {
            for effort in [Some("none"), None] {
                let (body, report) = responses_effort(model, effort);
                assert!(near(&body, "temperature", 0.2), "{model} {effort:?} {body}");
                assert!(near(&body, "top_p", 0.9), "{model} {body}");
                assert_eq!(
                    body.get("top_logprobs").and_then(Value::as_u64),
                    Some(2),
                    "{model}"
                );
                assert!(
                    report.events.iter().all(|event| {
                        event.path != "sampling.temperature" || event.action != LossAction::Drop
                    }),
                    "{model} {report:?}"
                );
            }
        }
    }

    #[test]
    fn chat_gpt_5_4_medium_omits_logprobs() {
        for model in ["gpt-5.4", "sxs-gpt-5.4", "gpt-5.4-20260101"] {
            let (body, report) = encode_on(
                Wire::ChatCompletions,
                model,
                IrSampling::patch(|sampling| {
                    sampling.max_tokens = Some(32);
                    sampling.temperature = Some(0.2);
                    sampling.reasoning_effort = Some("medium".into());
                    sampling.logprobs = Some(true);
                    sampling.top_logprobs = Some(2);
                }),
            );
            assert!(body.get("logprobs").is_none(), "{model} {body}");
            assert!(body.get("top_logprobs").is_none(), "{model} {body}");
            assert!(body.get("temperature").is_none(), "{model} {body}");
            assert_eq!(
                body.get("max_completion_tokens").and_then(Value::as_u64),
                Some(32),
                "{model}"
            );
            assert_event(
                &report,
                "sampling.logprobs",
                LossAction::Drop,
                super::MODEL_REJECTS_LOGPROBS_UNLESS_EFFORT_NONE,
            );
            assert_event(
                &report,
                "sampling.top_logprobs",
                LossAction::Drop,
                super::MODEL_REJECTS_LOGPROBS_UNLESS_EFFORT_NONE,
            );
            assert_event(
                &report,
                "sampling.temperature",
                LossAction::Drop,
                "o-series and gpt-5 Chat Completions reject temperature",
            );
            let (kept, kept_report) = chat_logprobs(model, Some("none"));
            assert_eq!(kept.get("logprobs").and_then(Value::as_bool), Some(true));
            assert_eq!(kept.get("top_logprobs").and_then(Value::as_u64), Some(2));
            assert!(
                kept_report.events.iter().all(|event| {
                    event.path != "sampling.logprobs" || event.action != LossAction::Drop
                }),
                "{model} {kept_report:?}"
            );
            let (unset, unset_report) = chat_logprobs(model, None);
            assert_eq!(unset.get("logprobs").and_then(Value::as_bool), Some(true));
            assert_eq!(unset.get("top_logprobs").and_then(Value::as_u64), Some(2));
            assert!(
                unset_report.events.iter().all(|event| {
                    (event.path != "sampling.logprobs" && event.path != "sampling.top_logprobs")
                        || event.action != LossAction::Drop
                }),
                "{model} {unset_report:?}"
            );
        }
        let (body, report) = chat_logprobs("gpt-5.40", Some("medium"));
        assert_eq!(body.get("logprobs").and_then(Value::as_bool), Some(true));
        assert_no_detail(&report, super::MODEL_REJECTS_LOGPROBS_UNLESS_EFFORT_NONE);
        let (none_temp, none_report) = encode_on(
            Wire::ChatCompletions,
            "gpt-5.4",
            IrSampling::patch(|sampling| {
                sampling.max_tokens = Some(16);
                sampling.temperature = Some(0.2);
                sampling.reasoning_effort = Some("none".into());
                sampling.logprobs = Some(true);
            }),
        );
        assert!(none_temp.get("temperature").is_none(), "{none_temp}");
        assert_eq!(
            none_temp.get("logprobs").and_then(Value::as_bool),
            Some(true)
        );
        assert_event(
            &none_report,
            "sampling.temperature",
            LossAction::Drop,
            "o-series and gpt-5 Chat Completions reject temperature",
        );
        assert_no_detail(
            &none_report,
            super::MODEL_REJECTS_TEMPERATURE_UNLESS_EFFORT_NONE,
        );
    }

    fn assert_gemini_drops_xhigh(model: &str) {
        for effort in ["xhigh", "x-high", " XHIGH "] {
            let (body, report) = encode_on(
                Wire::Gemini,
                model,
                IrSampling::patch(|sampling| {
                    sampling.reasoning_effort = Some(effort.into());
                    sampling.thinking_budget = Some(2048);
                }),
            );
            let config = thinking_config(&body);
            assert!(
                config.get("thinkingLevel").is_none(),
                "{model} {effort} {body}"
            );
            assert!(
                config.get("thinkingBudget").is_none(),
                "{model} {effort} {body}"
            );
            assert_ne!(
                config.get("thinkingLevel").and_then(Value::as_str),
                Some("high"),
                "{model}"
            );
            assert_event(
                &report,
                "sampling.reasoning_effort",
                LossAction::Drop,
                super::MODEL_REJECTS_THINKING_LEVEL_XHIGH,
            );
            assert_event(
                &report,
                "sampling.thinking_budget",
                LossAction::Drop,
                "thinking_budget and thinking_level are not supported together",
            );
            let level_drops = report
                .events
                .iter()
                .filter(|event| {
                    event.path == "sampling.reasoning_effort" && event.action == LossAction::Drop
                })
                .count();
            assert_eq!(level_drops, 1, "{model} {effort} {report:?}");
        }
        let (only, only_report) = encode_on(
            Wire::Gemini,
            model,
            IrSampling::patch(|sampling| {
                sampling.reasoning_effort = Some("xhigh".into());
            }),
        );
        assert!(
            thinking_config(&only).get("thinkingLevel").is_none(),
            "{model} {only}"
        );
        assert!(
            thinking_config(&only).get("thinkingBudget").is_none(),
            "{model} {only}"
        );
        assert!(
            !only.to_string().contains("thinkingBudget"),
            "{model} {only}"
        );
        assert_event(
            &only_report,
            "sampling.reasoning_effort",
            LossAction::Drop,
            super::MODEL_REJECTS_THINKING_LEVEL_XHIGH,
        );
        let (high, high_report) = encode_on(
            Wire::Gemini,
            model,
            IrSampling::patch(|sampling| {
                sampling.reasoning_effort = Some("high".into());
            }),
        );
        assert_eq!(
            thinking_config(&high)
                .get("thinkingLevel")
                .and_then(Value::as_str),
            Some("high"),
            "{model} {high}"
        );
        assert!(
            thinking_config(&high).get("thinkingBudget").is_none(),
            "{model}"
        );
        assert_no_detail(&high_report, super::MODEL_REJECTS_THINKING_LEVEL_XHIGH);
    }

    #[test]
    fn gemini_3_5_flash_drops_thinking_level_xhigh() {
        for model in [
            "gemini-3.5-flash",
            "gemini-3.5-flash-lite",
            "sxs-gemini-3.5-flash",
            "models/gemini-3.5-flash",
            "gemini-3.5-flash:tuned",
            "gemini-3-flash",
            "gemini-3-flash-preview",
        ] {
            assert_gemini_drops_xhigh(model);
        }
        for model in ["gemini-3-pro", "gemini-3.50", "sxs-gemini-3-pro"] {
            for effort in ["xhigh", "x-high"] {
                let (body, report) = encode_on(
                    Wire::Gemini,
                    model,
                    IrSampling::patch(|sampling| {
                        sampling.reasoning_effort = Some(effort.into());
                    }),
                );
                assert_eq!(
                    thinking_config(&body)
                        .get("thinkingLevel")
                        .and_then(Value::as_str),
                    Some("xhigh"),
                    "{model} {effort} {body}"
                );
                assert!(thinking_config(&body).get("thinkingBudget").is_none());
                assert_no_detail(&report, super::MODEL_REJECTS_THINKING_LEVEL_XHIGH);
            }
        }
    }

    #[test]
    fn gemini_3_1_pro_drops_thinking_level_xhigh() {
        for model in [
            "gemini-3.1-pro",
            "gemini-3.1-pro-preview",
            "gemini-3.1-flash-lite",
            "sxs-gemini-3.1-pro",
        ] {
            assert_gemini_drops_xhigh(model);
        }
    }

    #[test]
    fn gemini_2_5_pro_keeps_thinking_budget() {
        let (body, report) = encode_on(
            Wire::Gemini,
            "gemini-2.5-pro",
            IrSampling::patch(|sampling| {
                sampling.thinking_budget = Some(2048);
                sampling.reasoning_effort = Some("xhigh".into());
            }),
        );
        assert_eq!(
            thinking_config(&body).get("thinkingBudget"),
            Some(&json!(2048)),
            "{body}"
        );
        assert!(
            thinking_config(&body).get("thinkingLevel").is_none(),
            "{body}"
        );
        assert_event(
            &report,
            "sampling.reasoning_effort",
            LossAction::Drop,
            "model accepts thinkingBudget, not thinkingLevel",
        );
        assert_no_detail(&report, super::MODEL_REJECTS_THINKING_LEVEL_XHIGH);
        let (alone, alone_report) = encode_on(
            Wire::Gemini,
            "gemini-2.5-pro",
            IrSampling::patch(|sampling| {
                sampling.reasoning_effort = Some("x-high".into());
            }),
        );
        assert!(
            thinking_config(&alone).get("thinkingBudget").is_none(),
            "{alone}"
        );
        assert!(
            thinking_config(&alone).get("thinkingLevel").is_none(),
            "{alone}"
        );
        assert!(!alone.to_string().contains("thinkingBudget"), "{alone}");
        assert_event(
            &alone_report,
            "sampling.reasoning_effort",
            LossAction::Drop,
            "model accepts thinkingBudget, not thinkingLevel",
        );
        assert_no_detail(&alone_report, super::MODEL_REJECTS_THINKING_LEVEL_XHIGH);
    }

    fn near_number(body: &Value, key: &str, expect: f64) -> bool {
        body.get(key)
            .and_then(Value::as_f64)
            .is_some_and(|value| (value - expect).abs() < 1e-4)
    }

    fn assert_chat_drops_stop_and_penalties(model: &str) {
        let (body, report) = encode_on(
            Wire::ChatCompletions,
            model,
            IrSampling::patch(|sampling| {
                sampling.stop = vec!["END".into()];
                sampling.presence_penalty = Some(0.1);
                sampling.frequency_penalty = Some(0.2);
            }),
        );
        assert!(body.get("stop").is_none(), "{model} {body}");
        assert!(body.get("presence_penalty").is_none(), "{model} {body}");
        assert!(body.get("frequency_penalty").is_none(), "{model} {body}");
        assert_event(
            &report,
            "sampling.stop",
            LossAction::Drop,
            super::MODEL_REJECTS_STOP,
        );
        assert_event(
            &report,
            "sampling.presence_penalty",
            LossAction::Drop,
            super::MODEL_REJECTS_PRESENCE_PENALTY,
        );
        assert_event(
            &report,
            "sampling.frequency_penalty",
            LossAction::Drop,
            super::MODEL_REJECTS_FREQUENCY_PENALTY,
        );
        assert!(
            report.events.iter().all(|event| {
                !matches!(
                    event.path.as_str(),
                    "sampling.stop" | "sampling.presence_penalty" | "sampling.frequency_penalty"
                ) || event.detail != "no slot"
            }),
            "{model} {report:?}"
        );
    }

    #[test]
    fn chat_grok_4_7_omits_stop_and_penalties() {
        for model in [
            "grok-4.7",
            "grok-4.7-beta",
            "sxs-grok-4.7",
            "xai/grok-4.7",
            "grok-4.6",
            "grok-4.5",
            "grok-4.3",
            "grok-4.20-multi-agent",
            "grok-4.20-multi-agent-beta",
        ] {
            assert_chat_drops_stop_and_penalties(model);
        }
        let (stop_only, stop_report) = encode_on(
            Wire::ChatCompletions,
            "grok-4.7",
            IrSampling::patch(|sampling| {
                sampling.stop = vec!["END".into()];
            }),
        );
        assert!(stop_only.get("stop").is_none(), "{stop_only}");
        assert_event(
            &stop_report,
            "sampling.stop",
            LossAction::Drop,
            super::MODEL_REJECTS_STOP,
        );
        assert!(
            stop_report
                .events
                .iter()
                .all(|event| event.path != "sampling.presence_penalty"
                    && event.path != "sampling.frequency_penalty"),
            "{stop_report:?}"
        );
        let (penalty_only, penalty_report) = encode_on(
            Wire::ChatCompletions,
            "grok-4.7",
            IrSampling::patch(|sampling| {
                sampling.frequency_penalty = Some(0.2);
            }),
        );
        assert!(
            penalty_only.get("frequency_penalty").is_none(),
            "{penalty_only}"
        );
        assert_event(
            &penalty_report,
            "sampling.frequency_penalty",
            LossAction::Drop,
            super::MODEL_REJECTS_FREQUENCY_PENALTY,
        );
        assert!(
            penalty_report
                .events
                .iter()
                .all(|event| event.path != "sampling.stop"),
            "{penalty_report:?}"
        );
        for model in ["grok-4.70", "grok-4", "grok-4.20", "grok-4.2"] {
            let (body, report) = encode_on(
                Wire::ChatCompletions,
                model,
                IrSampling::patch(|sampling| {
                    sampling.stop = vec!["END".into()];
                    sampling.presence_penalty = Some(0.1);
                    sampling.frequency_penalty = Some(0.2);
                }),
            );
            assert_eq!(body.get("stop"), Some(&json!(["END"])), "{model} {body}");
            assert!(
                near_number(&body, "presence_penalty", 0.1),
                "{model} {body}"
            );
            assert!(
                near_number(&body, "frequency_penalty", 0.2),
                "{model} {body}"
            );
            assert_no_detail(&report, super::MODEL_REJECTS_STOP);
            assert_no_detail(&report, super::MODEL_REJECTS_PRESENCE_PENALTY);
            assert_no_detail(&report, super::MODEL_REJECTS_FREQUENCY_PENALTY);
        }
    }

    #[test]
    fn responses_grok_4_7_keeps_effort_xhigh() {
        for model in ["grok-4.7", "grok-4.6", "sxs-grok-4.7", "grok-4.7-beta"] {
            let (body, report) = encode_on(
                Wire::Responses,
                model,
                IrSampling::patch(|sampling| {
                    sampling.reasoning_effort = Some("xhigh".into());
                    sampling.stop = vec!["END".into()];
                    sampling.presence_penalty = Some(0.1);
                    sampling.frequency_penalty = Some(0.2);
                }),
            );
            assert_eq!(
                body.pointer("/reasoning/effort").and_then(Value::as_str),
                Some("xhigh"),
                "{model} {body}"
            );
            assert!(body.get("stop").is_none(), "{model} {body}");
            assert!(body.get("presence_penalty").is_none(), "{model} {body}");
            assert!(body.get("frequency_penalty").is_none(), "{model} {body}");
            assert_event(&report, "sampling.stop", LossAction::Drop, "no slot");
            assert_event(
                &report,
                "sampling.presence_penalty",
                LossAction::Drop,
                "no slot",
            );
            assert_event(
                &report,
                "sampling.frequency_penalty",
                LossAction::Drop,
                "no slot",
            );
            assert_no_detail(&report, super::MODEL_REJECTS_STOP);
            assert_no_detail(&report, super::MODEL_REJECTS_PRESENCE_PENALTY);
            assert_no_detail(&report, super::MODEL_REJECTS_FREQUENCY_PENALTY);
            assert_no_detail(&report, super::MODEL_REJECTS_EFFORT_XHIGH);
            assert_no_detail(&report, super::MODEL_REJECTS_THINKING_LEVEL_XHIGH);
        }
    }
}
