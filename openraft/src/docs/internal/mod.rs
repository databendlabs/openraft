#![doc = include_str!("internal.md")]

pub mod architecture {
    // Rustdoc does not copy image files. Include the rendered diagram so it works offline.
    #![doc = concat!(
        r#"<style>#openraft-task-diagram { margin: 0; } #openraft-task-diagram > svg { display: block; max-width: 100%; height: auto; }</style>"#,
        "\n\n",
        r#"<figure id="openraft-task-diagram" role="img" aria-label="RaftCore contains the Engine and executes its commands. It writes to the log store, sends commands to the state-machine worker, and drives replication, heartbeat, and snapshot tasks that contact peer nodes.">"#,
        include_str!("architecture.svg"),
        "</figure>\n\n",
        include_str!("architecture.md")
    )]
}

pub mod threading {
    #![doc = include_str!("threading.md")]
}
