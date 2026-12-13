package io.github.wangyingsm.drsg;

/** A strict or pinned replay had no recorded result for a tool call. */
public class ToolRefused extends Exception {

    /** A refusal for the server's reason {@code why}. */
    public ToolRefused(String why) {
        super("tool call refused: " + why);
    }
}
