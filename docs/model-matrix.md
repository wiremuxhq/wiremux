# Model matrix

The matrix does not discover brand-new vendor models by itself.
An id with no row keeps the default encode. Gap rows are not live
policy. This file is a render of the private table in
`crates/wiremux/src/map/matrix.rs`.

<!-- model-matrix:start -->
A blank Messages sampling cell means keep. A blank Messages effort cell means write the trimmed effort unchanged. A blank Gemini xhigh cell means allow.

| Stem | Norm | Match | Messages requested | Messages disabled | Messages tool | Messages sampling | Messages effort | Chat stop | GPT-5 sampling | Gemini thinking | Gemini xhigh | Chat max tokens | Status | Tracks |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `claude-opus-4-7` | messages | hyphen family | adaptive, reject manual | write disabled | keep | reject |  |  |  |  |  |  | contract | 823, 872 |
| `claude-opus-4-8` | messages | hyphen family | adaptive, reject manual | write disabled | keep | reject |  |  |  |  |  |  | contract | 823, 872 |
| `claude-opus-5` | messages | hyphen family | adaptive, reject manual | write disabled | keep | reject |  |  |  |  |  |  | contract | 823, 872 |
| `claude-sonnet-5` | messages | hyphen family | adaptive, reject manual | write disabled | keep | reject |  |  |  |  |  |  | contract | 823, 872 |
| `claude-fable-5` | messages | hyphen family | adaptive, reject manual | omit | force auto | keep |  |  |  |  |  |  | contract | 856 |
| `claude-mythos-5` | messages | hyphen family | adaptive, reject manual | omit | force auto | keep |  |  |  |  |  |  | contract | 856 |
| `claude-haiku-5-5` | messages | hyphen family | adaptive, reject manual | write disabled | keep | reject |  |  |  |  |  |  | contract | 857, 872 |
| `claude-opus-4-6` | messages | hyphen family | adaptive, deprecated budget | write disabled | keep |  | xhigh to max |  |  |  |  |  | contract | 858, 867 |
| `claude-sonnet-4-6` | messages | hyphen family | adaptive, deprecated budget | write disabled | keep |  | xhigh to max |  |  |  |  |  | contract | 858, 867 |
| `claude-opus-5-5` | messages | hyphen family | adaptive, reject manual | omit | force auto | keep |  |  |  |  |  |  | contract | 823, 865 |
| `claude-sonnet-5-5` | messages | hyphen family | adaptive, reject manual | between_tools | force auto | reject |  |  |  |  |  |  | contract | 823, 865 |
| `claude-opus-5-6` | messages | hyphen family | adaptive, reject manual | omit | force auto | reject |  |  |  |  |  |  | contract | 865 |
| `claude-sonnet-5-6` | messages | hyphen family | adaptive, reject manual | omit | force auto | reject |  |  |  |  |  |  | contract | 865 |
| `claude-fable-5-1` | messages | hyphen family | adaptive, reject manual | omit | force auto | reject |  |  |  |  |  |  | contract | 866 |
| `claude-fable-5-2` | messages | hyphen family | adaptive, reject manual | omit | force auto | reject |  |  |  |  |  |  | contract | 866 |
| `claude-mythos-5-1` | messages | hyphen family | adaptive, reject manual | omit | force auto | reject |  |  |  |  |  |  | contract | 866 |
| `claude-mythos-5-2` | messages | hyphen family | adaptive, reject manual | omit | force auto | reject |  |  |  |  |  |  | contract | 866 |
| `o3` | openai leaf | hyphen family except `o3-mini` |  |  |  |  |  | drop |  |  |  |  | contract | 823 |
| `o4-mini` | openai leaf | hyphen family |  |  |  |  |  | drop |  |  |  |  | contract | 823 |
| `o1` | openai leaf | hyphen family |  |  |  |  |  |  |  |  |  | max completion | contract |  |
| `o3` | openai leaf | hyphen family |  |  |  |  |  |  |  |  |  | max completion | contract |  |
| `o4` | openai leaf | hyphen family |  |  |  |  |  |  |  |  |  | max completion | contract |  |
| `gpt-5` | openai leaf | prefix `gpt-5` |  |  |  |  |  |  |  |  |  | max completion | contract |  |
| `gpt-5` | openai leaf | exact |  |  |  |  |  |  | always |  |  |  | contract | 823 |
| `gpt-5-20` | openai leaf | prefix `gpt-5-20` |  |  |  |  |  |  | always |  |  |  | contract |  |
| `gpt-5-mini` | openai leaf | hyphen family |  |  |  |  |  |  | always |  |  |  | contract |  |
| `gpt-5-nano` | openai leaf | hyphen family |  |  |  |  |  |  | always |  |  |  | contract |  |
| `gpt-5.1` | openai leaf | hyphen family |  |  |  |  |  |  | unless effort none |  |  |  | contract | 823 |
| `gpt-5.2` | openai leaf | hyphen family |  |  |  |  |  |  | unless effort none |  |  |  | contract |  |
| `gpt-5.4` | openai leaf | hyphen family |  |  |  |  |  |  | unless effort none |  |  |  | contract | 873 |
| `grok-4.7` | openai leaf | hyphen family |  |  |  |  |  | drop with penalties |  |  |  |  | contract | 875 |
| `grok-4.6` | openai leaf | hyphen family |  |  |  |  |  | drop with penalties |  |  |  |  | contract | 875 |
| `grok-4.5` | openai leaf | hyphen family |  |  |  |  |  | drop with penalties |  |  |  |  | contract | 875 |
| `grok-4.3` | openai leaf | hyphen family |  |  |  |  |  | drop with penalties |  |  |  |  | contract | 875 |
| `grok-4.20-multi-agent` | openai leaf | hyphen family |  |  |  |  |  | drop with penalties |  |  |  |  | contract | 875 |
| `gemini-2` | gemini leaf | generation `2` |  |  |  |  |  |  |  | budget not level |  |  | contract | 811, 823 |
| `gemini-3.5-flash` | gemini leaf | hyphen family |  |  |  |  |  |  |  |  | drop xhigh |  | contract | 874 |
| `gemini-3.5-flash-lite` | gemini leaf | hyphen family |  |  |  |  |  |  |  |  | drop xhigh |  | contract | 874 |
| `gemini-3.1-pro` | gemini leaf | hyphen family |  |  |  |  |  |  |  |  | drop xhigh |  | contract | 874 |
| `gemini-3.1-flash-lite` | gemini leaf | hyphen family |  |  |  |  |  |  |  |  | drop xhigh |  | contract | 874 |
| `gemini-3-flash` | gemini leaf | hyphen family |  |  |  |  |  |  |  |  | drop xhigh |  | contract | 874 |

## Negative ids

- `claude-fable-50`
- `myclaude-fable-5`
- `claude-mythos-preview`
- `claude-opus-4-70`
- `sxs-claude-opus-4-70`
- `myclaude-opus-4-7`
- `claude-opus-4-60`
- `claude-opus-4-5`
- `claude-sonnet-4-5`
- `claude-haiku-4-5`
- `claude-haiku-4-5-20251001`
- `claude-haiku-50`
- `claude-haiku-5`
- `claude-haiku-5-50`
- `myclaude-opus-5-6`
- `myclaude-sonnet-5-6`
- `myclaude-fable-5-2`
- `claude-opus-4-6extra`
- `claude-sonnet-4-6extra`

## Shorter-row ids

These ids match a shorter contract row. They are not default encode.

- `claude-opus-5-50` stays on `claude-opus-5`
- `claude-sonnet-5-50` stays on `claude-sonnet-5`
- `claude-fable-5-10` stays on `claude-fable-5`
- `claude-fable-5-1extra` stays on `claude-fable-5`
- `claude-mythos-5-10` stays on `claude-mythos-5`
- `claude-opus-5-6extra` stays on `claude-opus-5`

## Not model gates

- Converse thoughtSignature has no Converse slot (#848). No IR field.
- Responses cache breakpoints (#841, #851) are not model-id gates.
- Messages short retention (#854) is not a model-id gate.
<!-- model-matrix:end -->
