"""Names that must never appear in gated content but are not written in this public repository.

They come from `DESIGNOS_PRIVATE_BAN_TOKENS` (comma or space separated words) and from the untracked,
gitignored `.private-ban-tokens` file at the repository root (same format). `NEUTRAL_TOKEN` is always
banned, so the rejection path stays tested on a machine that has neither.
"""

import os
import pathlib
import re

ENV_VAR = "DESIGNOS_PRIVATE_BAN_TOKENS"
TOKEN_FILE = ".private-ban-tokens"
NEUTRAL_TOKEN = "acmecorp"
REPO_ROOT = pathlib.Path(__file__).resolve().parents[1]


def private_tokens(root: pathlib.Path = REPO_ROOT) -> list[str]:
    path = root / TOKEN_FILE
    text = path.read_text(encoding="utf-8") if path.is_file() else ""
    text += " " + os.environ.get(ENV_VAR, "")
    return sorted({word.lower() for word in re.split(r"[\s,]+", text) if word})


def banned_words(*words: str) -> tuple[str, ...]:
    """`words`, the neutral token and the private tokens, for substring deny lists."""
    return tuple(dict.fromkeys((*words, NEUTRAL_TOKEN, *private_tokens())))


def deny_regex(*words: str) -> re.Pattern[str]:
    return re.compile("|".join(map(re.escape, banned_words(*words))), re.I)
