//! Native `@deepseek-ai/dsh-agent-teams` (`agentTeams`) service module.

pub(super) const MODULE: &str = "@deepseek-ai/dsh-agent-teams";

pub(super) const EXPORTS: &str = r#"
export const DEFAULT_TEAM_NAME = 'default';
export const TeamId = id => id;
export const TeammateId = id => id;
export class AgentTeamError extends Error {
    constructor(message, code = 'AGENT_TEAM_ERROR') {
        super(message);
        this.name = 'AgentTeamError';
        this.code = code;
    }
}
export default Object.freeze({ DEFAULT_TEAM_NAME, TeamId, TeammateId, AgentTeamError });
"#;

pub(super) const SERVICE: &str = include_str!("teams.js");
