use super::InflightId;

#[test]
fn test_display() {
    assert_eq!("7", InflightId::new(7).to_string());
}

#[test]
fn test_deref() {
    assert_eq!(7, *InflightId::new(7));
}
