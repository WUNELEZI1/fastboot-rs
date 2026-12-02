//! 自实现的轻量错误类型，替代 `anyhow` 依赖。
//!
//! 设计目标：保留 `anyhow` 的核心易用性——任意标准错误可经 `?` 透传，`bail!` / `anyhow!`
//! 宏（定义于 crate 根 `main.rs`）按 `format!` 语法构造消息——但**不引入任何外部 crate**，
//! 契合本项目"零 DLL / 极简依赖 / 单文件可执行"的定位。体积上比拉入 `anyhow` 整个 crate
//! 更小，且无间接依赖。
//!
//! 注意：`Error` 自身**不**实现 `std::error::Error`，以避免与下方 blanket `From` 实现产生
//! "为自身实现 From" 的 coherence 冲突（标准库已有 `impl<T> From<T> for T`）。消息类错误由
//! [`Error::msg`] 构造，不经 `From<String>`。

use std::fmt;

/// 通用错误：包装任意实现了 `std::error::Error` 的错误，或一条由 [`Error::msg`] 构造的消息。
pub struct Error {
    inner: Box<dyn std::error::Error + Send + Sync>,
}

/// 由消息字符串构造的简易错误（供 `bail!` / `anyhow!` 使用）。
struct MsgError(String);

impl fmt::Display for MsgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl fmt::Debug for MsgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("MsgError").field(&self.0).finish()
    }
}
impl std::error::Error for MsgError {}

impl Error {
    /// 由消息构造错误（等效于 `anyhow!` 宏）。
    pub fn msg(s: impl Into<String>) -> Self {
        Error {
            inner: Box::new(MsgError(s.into())),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.inner)
    }
}
impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.inner)
    }
}

/// 任意标准错误 -> `Error`：使 `?` 对 `io::Error` / `ParseIntError` / `SparseError` 等直接生效。
///
/// 这里只保留这一条 blanket 实现（不再为 `String` / `&str` 单独实现 `From`，
/// 否则编译器会因"上游未来可能给 `String` 实现 `std::error::Error`"而判定与本条重叠冲突）。
impl<E: std::error::Error + Send + Sync + 'static> From<E> for Error {
    fn from(e: E) -> Self {
        Error { inner: Box::new(e) }
    }
}

/// 结果别名（替代 `anyhow::Result`）。
pub type Result<T> = std::result::Result<T, Error>;
