//! The check a run gets when `[[replay.check]]` names none: its final answer,
//! read for signs that it failed or succeeded.
//!
//! A run passes unless its answer shows a sign of failure and none of success;
//! an answer with neither, or no answer, passes. A sign is not counted when a
//! negation comes before it in the same clause, so "no errors" is not a failure
//! and "could not finish" is not a success.

use std::sync::LazyLock;

use regex::Regex;

/// The name the check is reported and stored under.
pub const OUTCOME: &str = "outcome";

/// Words an agent reports a failure with.
static FAILURE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:errors?|fail(?:s|ed|ing|ures?)?|unable|cannot|can't|couldn't|could not|exceptions?|traceback|panic(?:ked)?|crash(?:ed|es)?|timed out|denied|not found|broken|issues?|problems?|unfortunately|sorry|apologi[sz]e)\b|失败|错误|报错|无法|不能|未能|问题|异常|崩溃|超时|抱歉|遗憾",
    )
    .expect("valid")
});

/// Words an agent reports a success with.
static SUCCESS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:done|complete[sd]?|success|successful|successfully|succeed(?:ed|s)?|fixed|resolved|pass(?:ed|es|ing)?|works|working|implemented|finished|ready)\b|✅|✓|成功|完成|已修复|已解决|通过|搞定",
    )
    .expect("valid")
});

/// A negation, then no clause break, up to the end of the text before a sign.
static NEGATED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:\b(?:no|not|without|never|zero|0)\b|n't\b|没有|没|无|未|不)[^.!?;,:\n。！？；，：]{0,16}$",
    )
    .expect("valid")
});

/// Whether an answer reads as a success, or is unclear.
pub fn passed(answer: &str) -> bool {
    !said(&FAILURE, answer) || said(&SUCCESS, answer)
}

/// Whether `answer` holds a match of `sign` that no negation comes before.
fn said(sign: &Regex, answer: &str) -> bool {
    sign.find_iter(answer)
        .any(|m| !NEGATED.is_match(&answer[..m.start()]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_with_no_success_fails() {
        assert!(!passed("The build failed with 3 errors."));
        assert!(!passed("I couldn't find the config file."));
        assert!(!passed("Sorry, the API returned a timeout."));
        assert!(!passed("I could not finish the migration."));
        assert!(!passed("测试失败，请检查日志。"));
        assert!(!passed("无法完成这个任务。"));
    }

    #[test]
    fn a_success_sign_passes_even_beside_a_failure() {
        assert!(passed("Fixed the failing test; all tests pass."));
        assert!(passed("修复了报错，测试已通过。"));
        assert!(passed("Done ✅"));
    }

    #[test]
    fn a_negated_sign_is_not_counted() {
        assert!(passed("Ran the suite: no errors found."));
        assert!(passed("It ran without any issues."));
        assert!(passed("0 failed"));
        assert!(passed("没有发现问题。"));
        assert!(!passed("The step is not complete, and the job failed."));
        assert!(!passed("未完成：部署失败。"));
    }

    #[test]
    fn an_answer_with_no_sign_or_none_at_all_passes() {
        assert!(passed("The region with the highest revenue is South."));
        assert!(passed(""));
    }

    #[test]
    fn a_negation_in_an_earlier_clause_does_not_reach_the_sign() {
        assert!(!passed("Not much to report, the deploy failed."));
    }
}
