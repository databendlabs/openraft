use pretty_assertions::assert_eq;

use crate::core::sm;
use crate::engine::Command;
use crate::engine::Engine;
use crate::engine::testing::UTConfig;

fn eng() -> Engine<UTConfig> {
    let mut eng = Engine::testing_default(0);
    eng.state.enable_validation(false); // Disable validation for incomplete state

    eng
}

/// A trigger queues a build only while no build is outstanding.
///
/// A trigger during a build is suppressed and leaves that build outstanding. The completion
/// notification clears the build flag, also when the state machine deferred the build and reports
/// no metadata, so the next trigger queues a new build.
#[test]
fn test_trigger_snapshot() -> anyhow::Result<()> {
    let mut eng = eng();

    assert_eq!(
        false,
        eng.state.io_state().building_snapshot(),
        "initially, snapshot is not triggered"
    );

    tracing::info!("--- first trigger: queues a build and marks it outstanding");
    {
        let got = eng.snapshot_handler().trigger_snapshot();

        assert_eq!(true, got);
        assert_eq!(true, eng.state.io_state().building_snapshot());
        assert_eq!(
            vec![Command::from(sm::Command::build_snapshot())],
            eng.output.take_commands()
        );
    }

    tracing::info!("--- second trigger before the build completes: suppressed, the first build stays outstanding");
    {
        let got = eng.snapshot_handler().trigger_snapshot();

        assert_eq!(false, got, "snapshot is already triggered");
        assert_eq!(true, eng.state.io_state().building_snapshot());
        assert_eq!(0, eng.output.take_commands().len());
    }

    tracing::info!("--- build completes without metadata: clears the build flag and queues nothing");
    {
        eng.on_building_snapshot_done(None);

        assert_eq!(false, eng.state.io_state().building_snapshot());
        assert_eq!(0, eng.output.take_commands().len());
    }

    tracing::info!("--- trigger after the build completes: queues exactly one new build");
    {
        let got = eng.snapshot_handler().trigger_snapshot();

        assert_eq!(true, got);
        assert_eq!(true, eng.state.io_state().building_snapshot());
        assert_eq!(
            vec![Command::from(sm::Command::build_snapshot())],
            eng.output.take_commands()
        );
    }

    Ok(())
}
