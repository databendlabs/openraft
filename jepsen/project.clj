(defproject jepsen.openraft "0.1.0-SNAPSHOT"
  :description "Jepsen tests for OpenRaft"
  :url "https://github.com/databendlabs/openraft"
  :license {:name "Apache License 2.0"
            :url "https://www.apache.org/licenses/LICENSE-2.0"}
  :dependencies [[org.clojure/clojure "1.12.5"]
                 [org.clojure/tools.cli "1.4.256"]
                 [jepsen "0.3.12-SNAPSHOT"]
                 [cheshire "5.6.3"]]
  ;; Maven Central's own hosts have failed from CI runners: repo1.maven.org
  ;; answered 403, and repo.maven.apache.org hung about 30 s per artifact,
  ;; which ran `lein deps` past the 30-minute Jepsen job timeout. Fetch
  ;; Central's artifacts from Google's mirror, and fall back to
  ;; repo.maven.apache.org when the mirror fails.
  :mirrors {"central" {:name "central-google"
                       :url "https://maven-central.storage-download.googleapis.com/maven2/"}}
  :repositories [["central-apache" {:url "https://repo.maven.apache.org/maven2/"
                                    :snapshots false}]]
  :jvm-opts ["-Djava.awt.headless=true"
             "-server"]
  :repl-options {:init-ns jepsen.openraft.cli}
  :aot [jepsen.openraft.cli]
  :main jepsen.openraft.cli)
