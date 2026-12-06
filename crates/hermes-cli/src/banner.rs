pub const REFORMED_CROSS_WIDTH: u16 = 22;
pub const REFORMED_CROSS_HEIGHT: u16 = 14;
// Composed with ApollinaireASCII.
pub const REFORMED_CROSS: &str = include_str!("reformed_cross.txt");

pub fn startup_banner() -> &'static str {
    "Reformed Agent"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_banner_names_reformed_agent() {
        assert_eq!(startup_banner(), "Reformed Agent");
    }
}
