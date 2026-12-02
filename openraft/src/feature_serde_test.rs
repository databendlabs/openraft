#[cfg(feature = "serde")]
mod serde_enabled {
    use crate::AppData;
    use crate::AppDataResponse;
    use crate::OptionalSerde;

    #[derive(Clone, Debug)]
    #[derive(serde::Serialize, serde::Deserialize)]
    #[derive(derive_more::Display)]
    struct SerdeEnabled {
        i: u32,
    }

    #[test]
    fn test_optional_serde_enabled() {
        /// A type that implements `OptionalSerde` implements `Serialize` and `Deserialize`.
        fn serde_it<T>(v: T)
        where T: OptionalSerde {
            let s = serde_json::to_string(&v).unwrap();
            assert_eq!(r#"{"i":3}"#, s);

            let decoded: T = serde_json::from_str(r#"{"i":5}"#).unwrap();
            let s = serde_json::to_string(&decoded).unwrap();
            assert_eq!(r#"{"i":5}"#, s);
        }

        serde_it(SerdeEnabled { i: 3 })
    }

    #[test]
    fn test_app_data_serde_enabled() {
        /// A type that implements `AppData` implements `Serialize` and `Deserialize`.
        fn serde_it<T>(v: T)
        where T: AppData {
            let s = serde_json::to_string(&v).unwrap();
            assert_eq!(r#"{"i":3}"#, s);

            let decoded: T = serde_json::from_str(r#"{"i":5}"#).unwrap();
            let s = serde_json::to_string(&decoded).unwrap();
            assert_eq!(r#"{"i":5}"#, s);
        }

        serde_it(SerdeEnabled { i: 3 })
    }

    #[test]
    fn test_app_data_response_serde_enabled() {
        /// A type that implements `AppDataResponse` implements `Serialize` and `Deserialize`.
        fn serde_it<T>(v: T)
        where T: AppDataResponse {
            let s = serde_json::to_string(&v).unwrap();
            assert_eq!(r#"{"i":3}"#, s);

            let decoded: T = serde_json::from_str(r#"{"i":5}"#).unwrap();
            let s = serde_json::to_string(&decoded).unwrap();
            assert_eq!(r#"{"i":5}"#, s);
        }

        serde_it(SerdeEnabled { i: 3 })
    }
}

#[cfg(not(feature = "serde"))]
mod serde_disabled {

    use crate::AppData;
    use crate::AppDataResponse;
    use crate::OptionalSerde;

    #[derive(Clone, Debug)]
    #[derive(derive_more::Display)]
    struct SerdeDisabled {
        #[allow(dead_code)]
        i: u32,
    }

    #[test]
    fn test_optional_serde_disabled() {
        /// Any value implements
        fn accept_any_value(v: impl OptionalSerde) {
            let _ = v;
        }

        accept_any_value(SerdeDisabled { i: 3 });
        accept_any_value(1u32);
    }

    #[test]
    fn test_app_data_serde_disabled() {
        fn accept_any_value(v: impl AppData) {
            let _ = v;
        }

        accept_any_value(SerdeDisabled { i: 3 });
        accept_any_value(1u32);
    }

    #[test]
    fn test_app_data_response_serde_disabled() {
        fn accept_any_value(v: impl AppDataResponse) {
            let _ = v;
        }

        accept_any_value(SerdeDisabled { i: 3 });
        accept_any_value(1u32);
    }
}
