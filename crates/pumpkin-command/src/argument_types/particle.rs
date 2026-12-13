mod options;

use crate::argument_types::FromStringReader;
use crate::argument_types::argument_type::{ArgumentType, JavaClientArgumentType};
use crate::argument_types::nbt::NbtCompoundArgumentType;
use crate::context::command_context::CommandContext;
use crate::errors::command_syntax_error::CommandSyntaxError;
use crate::errors::error_types::CommandErrorType;
use crate::string_reader::StringReader;
use crate::suggestion::suggestions::{Suggestions, SuggestionsBuilder};
use pumpkin_data::particle::Particle;
use pumpkin_data::translation;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::identifier::Identifier;
use pumpkin_util::text::TextComponent;

pub const ERROR_UNKNOWN_PARTICLE: CommandErrorType<1> = CommandErrorType::new(
    translation::java::PARTICLE_NOTFOUND,
    translation::bedrock::COMMANDS_PARTICLE_NOTFOUND,
);

pub const ERROR_INVALID_OPTIONS: CommandErrorType<1> = CommandErrorType::new(
    translation::java::PARTICLE_INVALIDOPTIONS,
    translation::java::PARTICLE_INVALIDOPTIONS,
);

/// A particle type with its options, vanilla's `ParticleOptions`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParticleOptions {
    pub particle: Particle,
    /// The options as the type's `streamCodec()` writes them: the packet's particle data.
    pub data: Vec<u8>,
}

/// `ParticleArgument`: a particle's name, then its options as SNBT (`dust{color:...,scale:1}`).
pub struct ParticleArgumentType;

impl<S: crate::source::CommandSource> ArgumentType<S> for ParticleArgumentType {
    type Item = ParticleOptions;

    fn parse(&self, reader: &mut StringReader) -> Result<Self::Item, CommandSyntaxError> {
        let identifier = Identifier::from_reader(reader)?;
        let particle = Particle::from_name(identifier.path())
            .or_else(|| Particle::from_name(&identifier.to_string()))
            .ok_or_else(|| {
                ERROR_UNKNOWN_PARTICLE.create(reader, TextComponent::text(identifier.to_string()))
            })?;
        let options = if reader.peek() == Some('{') {
            ArgumentType::<S>::parse(&NbtCompoundArgumentType, reader)?
        } else {
            NbtCompound::new()
        };
        let data = options::encode(particle, &options).map_err(|message| {
            ERROR_INVALID_OPTIONS.create_without_context(TextComponent::text(message))
        })?;
        Ok(ParticleOptions { particle, data })
    }

    fn client_side_parser(&self) -> JavaClientArgumentType {
        JavaClientArgumentType::Particle
    }

    fn examples(&self) -> Vec<String> {
        vec![
            "angry_villager".to_string(),
            "minecraft:angry_villager".to_string(),
            "block{block_state:dirt}".to_string(),
        ]
    }

    fn list_suggestions(
        &self,
        _context: &CommandContext<S>,
        builder: SuggestionsBuilder,
    ) -> Suggestions {
        let particles = (0..=u16::MAX)
            .map_while(Particle::from_id)
            .map(|p| p.to_name().to_string())
            .collect();
        builder.filter_and_suggest_lowercase(particles).build()
    }
}

impl ParticleArgumentType {
    pub fn get<S: crate::source::CommandSource>(
        context: &CommandContext<S>,
        name: &str,
    ) -> Result<ParticleOptions, CommandSyntaxError> {
        context.get_argument::<ParticleOptions>(name).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::DummySource;

    fn parse(input: &str) -> Result<ParticleOptions, CommandSyntaxError> {
        ArgumentType::<DummySource>::parse(&ParticleArgumentType, &mut StringReader::new(input))
    }

    #[test]
    fn a_particle_without_options_parses() {
        let parsed = parse("minecraft:flame").unwrap();
        assert_eq!(parsed.particle, Particle::Flame);
        assert!(parsed.data.is_empty());
    }

    #[test]
    fn options_follow_the_name() {
        let parsed = parse("current_down{radius:0.75f} ~ ~ ~").unwrap();
        assert_eq!(parsed.particle, Particle::CurrentDown);
        assert_eq!(parsed.data, 0.75f32.to_be_bytes());
    }

    #[test]
    fn missing_options_are_an_error() {
        assert!(parse("dust").is_err());
        assert!(parse("no_such_particle").is_err());
    }
}
